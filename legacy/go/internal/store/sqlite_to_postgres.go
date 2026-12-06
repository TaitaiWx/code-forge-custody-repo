package store

import (
	"context"
	"database/sql"
	"fmt"
	"io/fs"
	"net/url"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	"github.com/jackc/pgx/v5"
)

type MigrationCounts struct {
	Tables int
	Rows   int64
}

// MigrateSQLiteToPostgres copies an offline, already migrated SQLite store into
// an empty PostgreSQL schema. The database switch and data directory remain
// under the operator's control. Schema setup and copying commit together.
func MigrateSQLiteToPostgres(ctx context.Context, sqlitePath, postgresDSN string) (MigrationCounts, error) {
	dsn, err := url.Parse(postgresDSN)
	if err != nil || (dsn.Scheme != "postgres" && dsn.Scheme != "postgresql") {
		return MigrationCounts{}, fmt.Errorf("target must be a PostgreSQL URL")
	}
	path, err := filepath.Abs(sqlitePath)
	if err != nil {
		return MigrationCounts{}, err
	}
	sourceURL := url.URL{Scheme: "file", Path: path, RawQuery: "mode=ro"}
	db, err := sql.Open("sqlite", sourceURL.String())
	if err != nil {
		return MigrationCounts{}, fmt.Errorf("open source: %w", err)
	}
	defer db.Close()
	source, err := db.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if err != nil {
		return MigrationCounts{}, fmt.Errorf("read SQLite snapshot: %w", err)
	}
	defer source.Rollback()

	files, err := fs.Glob(migrationsFS, "migrations/postgres/[0-9][0-9][0-9][0-9]_*.sql")
	if err != nil || len(files) == 0 {
		return MigrationCounts{}, fmt.Errorf("compiled PostgreSQL schema migrations are unavailable")
	}
	var versions []int
	for _, file := range files {
		version, err := strconv.Atoi(filepath.Base(file)[:4])
		if err != nil {
			return MigrationCounts{}, fmt.Errorf("invalid migration name %q: %w", file, err)
		}
		versions = append(versions, version)
	}
	if err := verifySQLiteSchema(ctx, source, versions); err != nil {
		return MigrationCounts{}, err
	}

	conn, err := pgx.Connect(ctx, postgresDSN)
	if err != nil {
		return MigrationCounts{}, fmt.Errorf("connect to target: %w", err)
	}
	defer func() { _ = conn.Close(context.Background()) }()
	target, err := conn.Begin(ctx)
	if err != nil {
		return MigrationCounts{}, err
	}
	defer func() { _ = target.Rollback(context.Background()) }()
	if err := prepareMigrationTarget(ctx, target, files, versions); err != nil {
		return MigrationCounts{}, err
	}

	tables, err := migrationTables(ctx, source, target)
	if err != nil {
		return MigrationCounts{}, err
	}
	if len(tables) == 0 {
		return MigrationCounts{}, fmt.Errorf("compiled schemas contain no data tables")
	}
	names := make([]string, 0, len(tables))
	for _, table := range tables {
		names = append(names, table.nameSQL)
	}
	// Remove only the defaults from the new schema created in this transaction.
	if _, err := target.Exec(ctx, "TRUNCATE TABLE "+strings.Join(names, ", ")); err != nil {
		return MigrationCounts{}, fmt.Errorf("clear bootstrap defaults: %w", err)
	}
	if _, err := target.Exec(ctx, `ALTER TABLE audit_events DISABLE TRIGGER audit_sink_enqueue;
		ALTER TABLE repos DISABLE TRIGGER search_repo_change;
		ALTER TABLE users DISABLE TRIGGER search_user_change;
		ALTER TABLE orgs DISABLE TRIGGER reserve_org_namespace;
		ALTER TABLE users DISABLE TRIGGER reserve_user_namespace`); err != nil {
		return MigrationCounts{}, fmt.Errorf("pause derived data and namespace triggers during database import: %w", err)
	}
	restoreConstraints, err := deferMigrationConstraints(ctx, target)
	if err != nil {
		return MigrationCounts{}, err
	}
	result := MigrationCounts{Tables: len(tables)}
	for i := range tables {
		count, err := copyMigrationTable(ctx, source, target, tables[i])
		if err != nil {
			return MigrationCounts{}, fmt.Errorf("copy table %s: %w", tables[i].name, err)
		}
		tables[i].expectedRows = count
		result.Rows += count
	}
	if err := restoreConstraints(); err != nil {
		return MigrationCounts{}, err
	}
	if _, err := target.Exec(ctx, `SELECT rebuild_entity_search(), rebuild_account_namespace_claims();
		ALTER TABLE audit_events ENABLE TRIGGER audit_sink_enqueue;
		ALTER TABLE repos ENABLE TRIGGER search_repo_change;
		ALTER TABLE users ENABLE TRIGGER search_user_change;
		ALTER TABLE orgs ENABLE TRIGGER reserve_org_namespace;
		ALTER TABLE users ENABLE TRIGGER reserve_user_namespace`); err != nil {
		return MigrationCounts{}, fmt.Errorf("rebuild derived indexes and restore triggers after database import: %w", err)
	}
	for _, table := range tables {
		if err := verifyMigratedTable(ctx, source, target, table); err != nil {
			return MigrationCounts{}, fmt.Errorf("verify table %s: %w", table.name, err)
		}
	}
	if err := target.Commit(ctx); err != nil {
		return MigrationCounts{}, fmt.Errorf("commit imported data: %w", err)
	}
	return result, nil
}

func verifySQLiteSchema(ctx context.Context, source *sql.Tx, expected []int) error {
	var status string
	if err := source.QueryRowContext(ctx, "PRAGMA quick_check(1)").Scan(&status); err != nil {
		return fmt.Errorf("check SQLite integrity: %w", err)
	}
	if status != "ok" {
		return fmt.Errorf("SQLite integrity check failed: %s", status)
	}
	rows, err := source.QueryContext(ctx, "SELECT version FROM schema_version ORDER BY version")
	if err != nil {
		return fmt.Errorf("read SQLite schema version: %w", err)
	}
	defer rows.Close()
	var actual []int
	for rows.Next() {
		var version int
		if err := rows.Scan(&version); err != nil {
			return err
		}
		actual = append(actual, version)
	}
	if err := rows.Err(); err != nil {
		return err
	}
	if !slices.Equal(actual, expected) {
		return fmt.Errorf("SQLite schema differs from this Forge version; apply its SQLite migrations before exporting")
	}
	return nil
}

func prepareMigrationTarget(ctx context.Context, target pgx.Tx, files []string, versions []int) error {
	var locked bool
	if err := target.QueryRow(ctx, `SELECT pg_try_advisory_xact_lock(`+postgresSchemaLockKey+`)`).Scan(&locked); err != nil {
		return fmt.Errorf("lock target schema: %w", err)
	}
	if !locked {
		return fmt.Errorf("another migration is already using the target schema")
	}
	var empty bool
	if err := target.QueryRow(ctx, `SELECT NOT EXISTS (
		SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
		WHERE n.nspname = current_schema() AND c.relkind IN ('r','p','v','m','f','S')
	)`).Scan(&empty); err != nil {
		return fmt.Errorf("check target schema: %w", err)
	}
	if !empty {
		return fmt.Errorf("target PostgreSQL schema must be empty; existing database objects were preserved")
	}
	if _, err := target.Exec(ctx, "CREATE TABLE schema_version (version INTEGER PRIMARY KEY)"); err != nil {
		return err
	}
	for i, file := range files {
		body, err := fs.ReadFile(migrationsFS, file)
		if err != nil {
			return err
		}
		if _, err := target.Exec(ctx, string(body)); err != nil {
			return fmt.Errorf("apply %s: %w", file, err)
		}
		if _, err := target.Exec(ctx, "INSERT INTO schema_version (version) VALUES ($1)", versions[i]); err != nil {
			return fmt.Errorf("record %s: %w", file, err)
		}
	}
	return nil
}

type migrationColumn struct {
	name, sequence string
}

type migrationTable struct {
	name, nameSQL string
	columns       []migrationColumn
	expectedRows  int64
}

func migrationTables(ctx context.Context, source *sql.Tx, target pgx.Tx) ([]migrationTable, error) {
	sourceRows, err := source.QueryContext(ctx, `SELECT name FROM pragma_table_list
		WHERE schema='main' AND type IN ('table','virtual')
		  AND name NOT LIKE 'sqlite\_%' ESCAPE '\' AND name NOT IN ('schema_version', 'entity_index')`)
	if err != nil {
		return nil, fmt.Errorf("list SQLite tables: %w", err)
	}
	defer sourceRows.Close()
	sourceTables := map[string]bool{}
	for sourceRows.Next() {
		var name string
		if err := sourceRows.Scan(&name); err != nil {
			return nil, err
		}
		sourceTables[name] = true
	}
	if err := sourceRows.Err(); err != nil {
		return nil, err
	}

	targetRows, err := target.Query(ctx, `SELECT c.table_schema, c.table_name, c.column_name,
		COALESCE(pg_get_serial_sequence(format('%I.%I', c.table_schema, c.table_name), c.column_name), '')
		FROM information_schema.columns c JOIN information_schema.tables t
		  ON (c.table_catalog, c.table_schema, c.table_name) = (t.table_catalog, t.table_schema, t.table_name)
		WHERE c.table_schema = current_schema()
		  AND c.table_name NOT IN ('schema_version', 'entity_index', 'account_namespace_claims')
		  AND t.table_type = 'BASE TABLE' AND c.is_generated = 'NEVER'
		ORDER BY c.table_name, c.ordinal_position`)
	if err != nil {
		return nil, fmt.Errorf("list PostgreSQL columns: %w", err)
	}
	defer targetRows.Close()
	var tables []migrationTable
	for targetRows.Next() {
		var schema, table, column, sequence string
		if err := targetRows.Scan(&schema, &table, &column, &sequence); err != nil {
			return nil, err
		}
		if len(tables) == 0 || tables[len(tables)-1].name != table {
			if !sourceTables[table] {
				return nil, fmt.Errorf("SQLite table %q is missing", table)
			}
			delete(sourceTables, table)
			tables = append(tables, migrationTable{name: table, nameSQL: pgx.Identifier{schema, table}.Sanitize()})
		}
		last := &tables[len(tables)-1]
		last.columns = append(last.columns, migrationColumn{name: column, sequence: sequence})
	}
	if err := targetRows.Err(); err != nil {
		return nil, err
	}
	for name := range sourceTables {
		return nil, fmt.Errorf("SQLite table %q has no PostgreSQL equivalent", name)
	}
	return tables, nil
}

func deferMigrationConstraints(ctx context.Context, target pgx.Tx) (func() error, error) {
	rows, err := target.Query(ctx, `SELECT n.nspname, r.relname, c.conname
		FROM pg_constraint c JOIN pg_class r ON r.oid = c.conrelid
		JOIN pg_namespace n ON n.oid = r.relnamespace
		WHERE n.nspname = current_schema() AND c.contype = 'f' AND NOT c.condeferrable`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var changes []string
	for rows.Next() {
		var schema, table, name string
		if err := rows.Scan(&schema, &table, &name); err != nil {
			return nil, err
		}
		changes = append(changes, "ALTER TABLE "+pgx.Identifier{schema, table}.Sanitize()+
			" ALTER CONSTRAINT "+pgx.Identifier{name}.Sanitize())
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	for _, change := range changes {
		if _, err := target.Exec(ctx, change+" DEFERRABLE INITIALLY IMMEDIATE"); err != nil {
			return nil, fmt.Errorf("defer foreign keys: %w", err)
		}
	}
	if _, err := target.Exec(ctx, "SET CONSTRAINTS ALL DEFERRED"); err != nil {
		return nil, err
	}
	return func() error {
		if _, err := target.Exec(ctx, "SET CONSTRAINTS ALL IMMEDIATE"); err != nil {
			return fmt.Errorf("verify foreign keys: %w", err)
		}
		for _, change := range changes {
			if _, err := target.Exec(ctx, change+" NOT DEFERRABLE"); err != nil {
				return fmt.Errorf("restore foreign-key enforcement: %w", err)
			}
		}
		return nil
	}, nil
}

func copyMigrationTable(ctx context.Context, source *sql.Tx, target pgx.Tx, table migrationTable) (int64, error) {
	sourceCols, err := source.QueryContext(ctx, "SELECT name FROM pragma_table_xinfo(?) WHERE hidden = 0", table.name)
	if err != nil {
		return 0, err
	}
	defer sourceCols.Close()
	available := map[string]bool{}
	for sourceCols.Next() {
		var name string
		if err := sourceCols.Scan(&name); err != nil {
			return 0, err
		}
		available[name] = true
	}
	if err := sourceCols.Err(); err != nil {
		return 0, err
	}
	if len(table.columns) != len(available) {
		return 0, fmt.Errorf("column counts differ; expected %d, found %d", len(table.columns), len(available))
	}
	var cols []string
	for _, column := range table.columns {
		if !available[column.name] {
			return 0, fmt.Errorf("SQLite column %q is missing", column.name)
		}
		cols = append(cols, pgx.Identifier{column.name}.Sanitize())
	}
	query := "SELECT " + strings.Join(cols, ", ") + " FROM " + pgx.Identifier{table.name}.Sanitize()
	rows, err := source.QueryContext(ctx, query)
	if err != nil {
		return 0, err
	}
	defer rows.Close()

	// Keep batches below PostgreSQL's bind limit and bound their memory footprint.
	const batchRows = 128
	insert := "INSERT INTO " + table.nameSQL + " (" + strings.Join(cols, ", ") + ") VALUES "
	values := make([]any, batchRows*len(cols))
	var grouped []string
	var copied int64
	for rows.Next() {
		offset := len(grouped) * len(cols)
		var pointers []any
		var placeholders []string
		for i := range cols {
			pointers = append(pointers, &values[offset+i])
			placeholders = append(placeholders, "$"+strconv.Itoa(offset+i+1))
		}
		if err := rows.Scan(pointers...); err != nil {
			return 0, err
		}
		grouped = append(grouped, "("+strings.Join(placeholders, ", ")+")")
		if len(grouped) == batchRows {
			if _, err := target.Exec(ctx, insert+strings.Join(grouped, ", "), values...); err != nil {
				return 0, err
			}
			copied += int64(len(grouped))
			grouped = grouped[:0]
		}
	}
	if err := rows.Err(); err != nil {
		return 0, err
	}
	if len(grouped) != 0 {
		if _, err := target.Exec(ctx, insert+strings.Join(grouped, ", "), values[:len(grouped)*len(cols)]...); err != nil {
			return 0, err
		}
		copied += int64(len(grouped))
	}
	return copied, nil
}

func verifyMigratedTable(ctx context.Context, source *sql.Tx, target pgx.Tx, table migrationTable) error {
	var count int64
	if err := target.QueryRow(ctx, "SELECT count(*) FROM "+table.nameSQL).Scan(&count); err != nil {
		return err
	}
	if count != table.expectedRows {
		return fmt.Errorf("expected %d rows, found %d", table.expectedRows, count)
	}
	for _, column := range table.columns {
		if column.sequence == "" {
			continue
		}
		var legacyID, maxID int64
		if err := source.QueryRowContext(ctx, "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = ?), 0)", table.name).Scan(&legacyID); err != nil {
			return fmt.Errorf("read SQLite identity: %w", err)
		}
		if err := target.QueryRow(ctx, "SELECT COALESCE(MAX("+pgx.Identifier{column.name}.Sanitize()+"), 0) FROM "+table.nameSQL).Scan(&maxID); err != nil {
			return err
		}
		highWater := max(legacyID, maxID)
		if _, err := target.Exec(ctx, "SELECT setval($1::text::regclass, $2, $3)", column.sequence, max(1, highWater), highWater > 0); err != nil {
			return fmt.Errorf("set PostgreSQL identity: %w", err)
		}
	}
	return nil
}
