package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net/http"
	"net/http/cookiejar"
	"net/url"
	"os"
	"strings"
	"syscall"
	"time"

	"golang.org/x/term"
)

const authUsage = `forge auth — manage saved credentials

USAGE
  forge auth login [--host URL] [--user USER] [--token TOK]
  forge auth logout [--host URL]
  forge auth whoami [--host URL]

EXAMPLES
  forge auth login --host https://forge.example.com
    (prompts for user + token; stores in ~/.config/forge/config.json)

  forge auth logout --host https://forge.example.com
  forge auth whoami
`

func cmdAuth(args []string) {
	if len(args) == 0 {
		fmt.Fprint(os.Stderr, authUsage)
		os.Exit(2)
	}
	switch args[0] {
	case "login":
		authLogin(args[1:])
	case "logout":
		authLogout(args[1:])
	case "whoami":
		authWhoAmI(args[1:])
	default:
		fmt.Fprintf(os.Stderr, "unknown auth command: %s\n\n%s", args[0], authUsage)
		os.Exit(2)
	}
}

func authLogin(args []string) {
	fs := flag.NewFlagSet("auth login", flag.ExitOnError)
	host := fs.String("host", "", "forged base URL (e.g. https://forge.example.com)")
	user := fs.String("user", "", "username (prompted if empty)")
	token := fs.String("token", "", "existing PAT (else prompted; pass --password to mint a fresh one)")
	password := fs.String("password", "", "password — if set, the CLI logs in + mints a fresh PAT named 'forge-cli' automatically (no copy-paste)")
	_ = fs.Parse(args)

	if *host == "" {
		*host = prompt("Host (e.g. https://forge.example.com): ")
	}
	*host = strings.TrimRight(*host, "/")
	if *host == "" {
		die("host required")
	}
	if *user == "" {
		*user = prompt("Username: ")
	}
	if *user == "" {
		die("username required")
	}

	// Branch A: user supplied --password — mint a PAT automatically.
	if *password != "" {
		minted, err := mintPAT(*host, *user, *password)
		if err != nil {
			die("mint PAT: %v", err)
		}
		*token = minted
	} else if *token == "" {
		// Branch B: user pastes an existing PAT (the gh-style flow).
		fmt.Fprintln(os.Stderr, "Paste a PAT (web UI → Settings → Tokens), or re-run with --password to mint one.")
		*token = promptPassword("Token (forged_pat_…): ")
	}
	if *token == "" {
		die("token required")
	}

	cfg, err := loadConfig()
	if err != nil {
		die("%v", err)
	}
	cfg.Hosts[*host] = HostCredential{User: *user, Token: *token}
	cfg.Active = *host
	if err := saveConfig(cfg); err != nil {
		die("save config: %v", err)
	}

	// Verify the token actually works — hit a Bearer-authenticated endpoint.
	cli := newHTTPClient(*host, cfg.Hosts[*host])
	var health map[string]any
	if err := cli.get("/api/health", &health); err != nil {
		fmt.Fprintf(os.Stderr, "warning: saved credentials but health check failed: %v\n", err)
	}
	fmt.Printf("Saved credentials for %s as %s\n", *host, *user)
}

// mintPAT performs the same dance a user does in the web UI: POST
// /api/auth/login with password → grab the session + CSRF cookies → POST
// /api/user/tokens with name=forge-cli to create a long-lived PAT → return
// the plaintext PAT.
//
// On forged this is a CSRF-protected flow because login + token-create are
// state-changing. We mirror exactly what a browser does.
func mintPAT(host, user, password string) (string, error) {
	jar, err := cookiejar.New(nil)
	if err != nil {
		return "", err
	}
	c := &http.Client{Jar: jar, Timeout: 30 * time.Second}

	// Step 1 — touch /api/health to receive the forged_csrf cookie.
	resp, err := c.Get(host + "/api/health")
	if err != nil {
		return "", fmt.Errorf("bootstrap csrf: %w", err)
	}
	resp.Body.Close()

	csrf := ""
	hostURL, _ := url.Parse(host)
	for _, ck := range jar.Cookies(hostURL) {
		if ck.Name == "forged_csrf" {
			csrf = ck.Value
			break
		}
	}

	// Step 2 — login. The /api/auth/login endpoint is csrf-exempt itself
	// but sets the session cookie we need afterwards.
	loginBody, _ := json.Marshal(map[string]string{"username": user, "password": password})
	loginReq, _ := http.NewRequest("POST", host+"/api/auth/login", bytes.NewReader(loginBody))
	loginReq.Header.Set("Content-Type", "application/json")
	loginResp, err := c.Do(loginReq)
	if err != nil {
		return "", fmt.Errorf("login: %w", err)
	}
	defer loginResp.Body.Close()
	if loginResp.StatusCode >= 300 {
		raw, _ := io.ReadAll(io.LimitReader(loginResp.Body, 1024))
		return "", fmt.Errorf("login: %d: %s", loginResp.StatusCode, strings.TrimSpace(string(raw)))
	}

	// Step 3 — POST /api/user/tokens with the CSRF header.
	tokBody, _ := json.Marshal(map[string]any{
		"name":   "forge-cli",
		"scopes": []string{"repo"},
	})
	tokReq, _ := http.NewRequest("POST", host+"/api/user/tokens", bytes.NewReader(tokBody))
	tokReq.Header.Set("Content-Type", "application/json")
	tokReq.Header.Set("X-CSRF-Token", csrf)
	tokResp, err := c.Do(tokReq)
	if err != nil {
		return "", fmt.Errorf("create token: %w", err)
	}
	defer tokResp.Body.Close()
	if tokResp.StatusCode >= 300 {
		raw, _ := io.ReadAll(io.LimitReader(tokResp.Body, 1024))
		return "", fmt.Errorf("create token: %d: %s", tokResp.StatusCode, strings.TrimSpace(string(raw)))
	}
	var out struct {
		Plain string `json:"plain"`
	}
	if err := json.NewDecoder(tokResp.Body).Decode(&out); err != nil {
		return "", fmt.Errorf("decode token response: %w", err)
	}
	if out.Plain == "" {
		return "", fmt.Errorf("token response missing .plain — server build too old?")
	}
	return out.Plain, nil
}

func authLogout(args []string) {
	fs := flag.NewFlagSet("auth logout", flag.ExitOnError)
	host := fs.String("host", "", "host to forget (default: active)")
	_ = fs.Parse(args)

	cfg, err := loadConfig()
	if err != nil {
		die("%v", err)
	}
	target := strings.TrimRight(*host, "/")
	if target == "" {
		target = cfg.Active
	}
	if target == "" {
		die("no host specified and none active")
	}
	if _, ok := cfg.Hosts[target]; !ok {
		fmt.Printf("No saved credentials for %s\n", target)
		return
	}
	delete(cfg.Hosts, target)
	if cfg.Active == target {
		cfg.Active = ""
		for k := range cfg.Hosts {
			cfg.Active = k
			break
		}
	}
	if err := saveConfig(cfg); err != nil {
		die("save config: %v", err)
	}
	fmt.Printf("Removed credentials for %s\n", target)
}

func authWhoAmI(args []string) {
	fs := flag.NewFlagSet("auth whoami", flag.ExitOnError)
	host := fs.String("host", "", "host to query (default: active)")
	_ = fs.Parse(args)

	cfg, err := loadConfig()
	if err != nil {
		die("%v", err)
	}
	target, err := resolveHost(*host, cfg)
	if err != nil {
		die("%v", err)
	}
	cred := credentialFor(cfg, target)
	if cred.User == "" {
		die("no credentials for %s — run `forge auth login --host %s`", target, target)
	}
	fmt.Printf("%s on %s\n", cred.User, target)
}

// prompt reads a line from stdin after writing a prompt to stderr. Trims the
// trailing newline. Empty input returns "".
func prompt(p string) string {
	fmt.Fprint(os.Stderr, p)
	s, err := bufio.NewReader(os.Stdin).ReadString('\n')
	if err != nil {
		return ""
	}
	return strings.TrimSpace(s)
}

// promptPassword reads a token from a TTY without echo. Falls back to stdin
// read when stdin isn't a TTY (so `echo $TOKEN | forge auth login` works in
// scripts).
func promptPassword(p string) string {
	fmt.Fprint(os.Stderr, p)
	fd := int(syscall.Stdin)
	if term.IsTerminal(fd) {
		b, err := term.ReadPassword(fd)
		fmt.Fprintln(os.Stderr)
		if err != nil {
			return ""
		}
		return strings.TrimSpace(string(b))
	}
	return prompt("")
}
