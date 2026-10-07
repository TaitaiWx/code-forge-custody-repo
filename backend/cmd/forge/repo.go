package main

import (
	"flag"
	"fmt"
	"net/url"
	"os"
	"os/exec"
	"strings"
)

func cmdRepo(args []string) {
	if len(args) == 0 {
		fmt.Fprintln(os.Stderr, "USAGE: forge repo <create|list|clone> ...")
		os.Exit(2)
	}
	switch args[0] {
	case "create":
		repoCreate(args[1:])
	case "list":
		repoList(args[1:])
	case "clone":
		repoClone(args[1:])
	default:
		fmt.Fprintf(os.Stderr, "unknown repo command: %s\n", args[0])
		os.Exit(2)
	}
}

func repoCreate(args []string) {
	fs := flag.NewFlagSet("repo create", flag.ExitOnError)
	private := fs.Bool("private", true, "make the repo private (default: true to match GH/GL convention)")
	public := fs.Bool("public", false, "shorthand for --private=false")
	desc := fs.String("description", "", "repository description")
	owner := fs.String("owner", "", "org to land the repo under (default: your user)")
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 1 {
		die("expected <name>: forge repo create <name>")
	}
	if *public {
		*private = false
	}
	name := fs.Arg(0)

	cfg, err := loadConfig()
	if err != nil {
		die("%v", err)
	}
	target, err := resolveHost(*host, cfg)
	if err != nil {
		die("%v", err)
	}
	cli := newHTTPClient(target, credentialFor(cfg, target))

	body := map[string]any{
		"name":        name,
		"description": *desc,
		"is_private":  *private,
	}
	if *owner != "" {
		body["owner"] = *owner
	}
	var resp struct {
		Name  string `json:"name"`
		Owner string `json:"owner"`
	}
	if err := cli.post("/api/repos", body, &resp); err != nil {
		die("%v", err)
	}
	slug := resp.Owner + "/" + resp.Name
	fmt.Printf("Created %s/%s\n", target, slug)
	fmt.Printf("Clone:  forge repo clone %s\n", slug)
}

func repoList(args []string) {
	fs := flag.NewFlagSet("repo list", flag.ExitOnError)
	owner := fs.String("owner", "", "user or org (default: your own account)")
	host := fs.String("host", "", "override host")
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
	cli := newHTTPClient(target, cred)
	who := *owner
	if who == "" {
		who = cred.User
	}
	if who == "" {
		die("no owner specified and no active user — run `forge auth login`")
	}
	var repos []struct {
		Owner       string `json:"owner"`
		Name        string `json:"name"`
		Description string `json:"description"`
		IsPrivate   bool   `json:"is_private"`
	}
	if err := cli.get("/api/users/"+url.PathEscape(who)+"/repos", &repos); err != nil {
		// Fall back to the alternate path some forged builds expose.
		if err2 := cli.get("/api/users/"+url.PathEscape(who), &struct {
			Repos *[]struct {
				Owner       string `json:"owner"`
				Name        string `json:"name"`
				Description string `json:"description"`
				IsPrivate   bool   `json:"is_private"`
			} `json:"repos"`
		}{&repos}); err2 != nil {
			die("%v", err)
		}
	}
	for _, r := range repos {
		vis := "public"
		if r.IsPrivate {
			vis = "private"
		}
		fmt.Printf("%-40s  %-7s  %s\n", r.Owner+"/"+r.Name, vis, r.Description)
	}
	if len(repos) == 0 {
		fmt.Fprintln(os.Stderr, "(no repos)")
	}
}

func repoClone(args []string) {
	fs := flag.NewFlagSet("repo clone", flag.ExitOnError)
	host := fs.String("host", "", "override host")
	dir := fs.String("dir", "", "target directory (default: repo name)")
	_ = fs.Parse(args)
	if fs.NArg() < 1 {
		die("expected <owner>/<repo>")
	}
	slug := fs.Arg(0)
	if !strings.Contains(slug, "/") {
		die("expected <owner>/<repo>, got %q", slug)
	}

	cfg, err := loadConfig()
	if err != nil {
		die("%v", err)
	}
	target, err := resolveHost(*host, cfg)
	if err != nil {
		die("%v", err)
	}
	cli := newHTTPClient(target, credentialFor(cfg, target))

	cloneURL := cli.gitCloneURL(slug)
	cmd := exec.Command("git", "clone", cloneURL, *dir)
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	if err := cmd.Run(); err != nil {
		die("git clone failed: %v", err)
	}
}
