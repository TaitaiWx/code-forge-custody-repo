package backup

import (
	"archive/tar"
	"bufio"
	"compress/gzip"
	"errors"
	"fmt"
	"io"
	"os"
)

const postgresDumpHeader = "PGDMP"

func postgresDumpReader(src io.Reader) (*bufio.Reader, error) {
	reader := bufio.NewReader(src)
	if prefix, err := reader.Peek(len(postgresDumpHeader)); err != nil || string(prefix) != postgresDumpHeader {
		return nil, errors.New("input is not a PostgreSQL custom-format dump")
	}
	return reader, nil
}

// OpenPostgresDump opens a standalone custom-format dump or the embedded dump
// in a Forge snapshot. Authenticate the complete archive before a restore can
// start writing to PostgreSQL. The returned stream reads from the same file.
func OpenPostgresDump(path, passphrase string) (io.ReadCloser, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	input, err := openPostgresDump(file, passphrase)
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return readCloser{Reader: input, Closer: file}, nil
}

func openPostgresDump(file *os.File, passphrase string) (io.Reader, error) {
	input, encrypted, err := ArchiveReader(file, passphrase)
	if err != nil {
		return nil, err
	}
	buffered := bufio.NewReader(input)
	prefix, err := buffered.Peek(2)
	if err != nil {
		return nil, fmt.Errorf("read backup header: %w", err)
	}
	archive := prefix[0] == 0x1f && prefix[1] == 0x8b
	if archive {
		_, containsDump, err := verifyTar(buffered)
		if err != nil {
			return nil, fmt.Errorf("verify snapshot: %w", err)
		}
		if !containsDump {
			return nil, errors.New("snapshot does not contain a PostgreSQL dump")
		}
	} else if !encrypted {
		return postgresDumpReader(buffered)
	} else if _, err := io.Copy(io.Discard, buffered); err != nil {
		return nil, fmt.Errorf("verify PostgreSQL dump: %w", err)
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		return nil, err
	}
	input, _, err = ArchiveReader(file, passphrase)
	if err != nil {
		return nil, err
	}
	if !archive {
		return postgresDumpReader(input)
	}
	return findDumpEntry(input)
}

func findDumpEntry(src io.Reader) (io.Reader, error) {
	gr, err := gzip.NewReader(src)
	if err != nil {
		return nil, err
	}
	tr := tar.NewReader(gr)
	for {
		hdr, err := tr.Next()
		if err != nil {
			_ = gr.Close()
			return nil, err
		}
		if IsPostgresDumpEntry(hdr.Name) {
			return tr, nil
		}
	}
}
