package store

import (
	"errors"
	"path/filepath"
	"strconv"
	"strings"
)

// CIArtifactKey builds a location under the configured artifact directory.
// Earlier versions stored the absolute path. Only its final generated filename
// survives migration to a new data directory.
func CIArtifactKey(pipelineID, jobID int64, storedPath string) (string, error) {
	name := filepath.Base(storedPath)
	if pipelineID <= 0 || jobID <= 0 || name == "." || name == ".." ||
		strings.ContainsAny(name, "/\\\x00\r\n") {
		return "", errors.New("invalid CI artifact location")
	}
	return filepath.Join(strconv.FormatInt(pipelineID, 10), strconv.FormatInt(jobID, 10), name), nil
}

func SharedArtifactKey(pipelineID, jobID int64, storedPath string) (string, error) {
	key, err := CIArtifactKey(pipelineID, jobID, storedPath)
	if err != nil {
		return "", err
	}
	return "artifacts/" + filepath.ToSlash(key), nil
}
