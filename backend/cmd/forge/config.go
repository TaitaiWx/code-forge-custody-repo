package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// Config persists per-host credentials. Format:
//
//	{
//	  "active": "https://forge.example.com",
//	  "hosts": {
//	    "https://forge.example.com": {"user":"alice","token":"forged_pat_..."}
//	  }
//	}
//
// On disk at $FORGE_CONFIG (if set) or ~/.config/forge/config.json. Mode 0600
// — the token is a password-equivalent and must not be world-readable.
type Config struct {
	Active string                    `json:"active,omitempty"`
	Hosts  map[string]HostCredential `json:"hosts,omitempty"`
}

type HostCredential struct {
	User  string `json:"user"`
	Token string `json:"token"`
}

func configPath() string {
	if p := os.Getenv("FORGE_CONFIG"); p != "" {
		return p
	}
	home, err := os.UserHomeDir()
	if err != nil {
		// Highly unusual on a real user machine; fall back to cwd so we still
		// have somewhere to write rather than panicking.
		return ".forge.json"
	}
	return filepath.Join(home, ".config", "forge", "config.json")
}

func loadConfig() (*Config, error) {
	path := configPath()
	data, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		return &Config{Hosts: map[string]HostCredential{}}, nil
	}
	if err != nil {
		return nil, fmt.Errorf("read %s: %w", path, err)
	}
	var c Config
	if err := json.Unmarshal(data, &c); err != nil {
		return nil, fmt.Errorf("parse %s: %w", path, err)
	}
	if c.Hosts == nil {
		c.Hosts = map[string]HostCredential{}
	}
	return &c, nil
}

func saveConfig(c *Config) error {
	path := configPath()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	tmp := path + ".tmp"
	data, err := json.MarshalIndent(c, "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

// resolveHost picks the host this command should target. Priority:
//
//  1. --host flag on the command (passed in flagHost)
//  2. $FORGE_HOST
//  3. config.active
//  4. error
//
// Normalizes by stripping any trailing slash so URL concat is clean.
func resolveHost(flagHost string, c *Config) (string, error) {
	host := flagHost
	if host == "" {
		host = os.Getenv("FORGE_HOST")
	}
	if host == "" {
		host = c.Active
	}
	if host == "" {
		return "", fmt.Errorf("no host configured — run `forge auth login --host <url>` first")
	}
	return strings.TrimRight(host, "/"), nil
}

// credentialFor looks up the saved credential for host, or returns an empty
// HostCredential if none was saved. Anonymous calls work for public endpoints
// so we don't error here.
func credentialFor(c *Config, host string) HostCredential {
	if cred, ok := c.Hosts[strings.TrimRight(host, "/")]; ok {
		return cred
	}
	return HostCredential{}
}
