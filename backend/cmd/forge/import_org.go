package main

import (
	"flag"
	"fmt"
	"os"
)

func cmdImportOrg(args []string) {
	fs := flag.NewFlagSet("import-org", flag.ExitOnError)
	token := fs.String("token", "", "GitHub PAT (for private repos / higher rate limit)")
	targetNS := fs.String("target-namespace", "", "forged namespace to land repos under (default: your user)")
	includePrivate := fs.Bool("include-private", false, "include private GH repos")
	includeForks := fs.Bool("include-forks", false, "include forks")
	includeArchived := fs.Bool("include-archived", false, "include archived")
	namePrefix := fs.String("name-prefix", "", "only import repos whose names start with this prefix")
	dryRun := fs.Bool("dry-run", false, "show the would-import list without doing anything")
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 1 {
		die("usage: forge import-org <github-org-or-user>")
	}
	org := fs.Arg(0)

	cli := mustCli(*host)
	body := map[string]any{
		"org":              org,
		"token":            *token,
		"target_namespace": *targetNS,
		"include_private":  *includePrivate,
		"include_forks":    *includeForks,
		"include_archived": *includeArchived,
		"name_prefix":      *namePrefix,
		"dry_run":          *dryRun,
	}
	var resp struct {
		Discovered int `json:"discovered"`
		Queued     int `json:"queued"`
		Items      []struct {
			Name      string `json:"name"`
			Status    string `json:"status"`
			Reason    string `json:"reason"`
			ImportID  int64  `json:"import_id"`
			SourceURL string `json:"source_url"`
		} `json:"items"`
		Note string `json:"note"`
	}
	if err := cli.post("/api/import-from-github", body, &resp); err != nil {
		die("%v", err)
	}

	fmt.Printf("Discovered: %d   Queued: %d\n", resp.Discovered, resp.Queued)
	fmt.Println()
	for _, it := range resp.Items {
		reason := ""
		if it.Reason != "" {
			reason = " (" + it.Reason + ")"
		}
		id := ""
		if it.ImportID > 0 {
			id = fmt.Sprintf("  import_id=%d", it.ImportID)
		}
		fmt.Printf("  %-9s  %-40s%s%s\n", it.Status, it.Name, reason, id)
	}
	if resp.Note != "" {
		fmt.Println()
		fmt.Fprintln(os.Stderr, resp.Note)
	}
}
