package main

import (
	"flag"
	"fmt"
	"os"
	"strconv"
	"strings"
)

func cmdPR(args []string) {
	if len(args) == 0 {
		fmt.Fprintln(os.Stderr, "USAGE: forge pr <list|view|create|merge> ...")
		os.Exit(2)
	}
	switch args[0] {
	case "list":
		prList(args[1:])
	case "view":
		prView(args[1:])
	case "create":
		prCreate(args[1:])
	case "merge":
		prMerge(args[1:])
	default:
		fmt.Fprintf(os.Stderr, "unknown pr command: %s\n", args[0])
		os.Exit(2)
	}
}

func mustOwnerRepo(arg string) (string, string) {
	parts := strings.SplitN(arg, "/", 2)
	if len(parts) != 2 || parts[0] == "" || parts[1] == "" {
		die("expected <owner>/<repo>, got %q", arg)
	}
	return parts[0], parts[1]
}

func prList(args []string) {
	fs := flag.NewFlagSet("pr list", flag.ExitOnError)
	state := fs.String("state", "open", "open | closed | merged | all")
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 1 {
		die("expected <owner>/<repo>")
	}
	owner, repo := mustOwnerRepo(fs.Arg(0))

	cli := mustCli(*host)
	var prs []struct {
		Number       int    `json:"number"`
		Title        string `json:"title"`
		State        string `json:"state"`
		Author       string `json:"author"`
		SourceBranch string `json:"source_branch"`
		TargetBranch string `json:"target_branch"`
	}
	path := fmt.Sprintf("/api/repos/%s/%s/pulls?state=%s", owner, repo, *state)
	if err := cli.get(path, &prs); err != nil {
		die("%v", err)
	}
	for _, p := range prs {
		fmt.Printf("#%-4d  %-9s  %-12s  %s → %s   %s\n",
			p.Number, p.State, p.Author, p.SourceBranch, p.TargetBranch, p.Title)
	}
	if len(prs) == 0 {
		fmt.Fprintf(os.Stderr, "(no %s PRs)\n", *state)
	}
}

func prView(args []string) {
	fs := flag.NewFlagSet("pr view", flag.ExitOnError)
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 2 {
		die("usage: forge pr view <owner>/<repo> <number>")
	}
	owner, repo := mustOwnerRepo(fs.Arg(0))
	num := fs.Arg(1)

	cli := mustCli(*host)
	var pr struct {
		Number       int    `json:"number"`
		Title        string `json:"title"`
		Description  string `json:"description"`
		State        string `json:"state"`
		Author       string `json:"author"`
		SourceBranch string `json:"source_branch"`
		TargetBranch string `json:"target_branch"`
		MergeCommit  string `json:"merge_commit,omitempty"`
	}
	if err := cli.get(fmt.Sprintf("/api/repos/%s/%s/pulls/%s", owner, repo, num), &pr); err != nil {
		die("%v", err)
	}
	fmt.Printf("#%d  %s  [%s]\n", pr.Number, pr.Title, pr.State)
	fmt.Printf("by %s   %s → %s\n", pr.Author, pr.SourceBranch, pr.TargetBranch)
	if pr.MergeCommit != "" {
		fmt.Printf("merged: %s\n", pr.MergeCommit[:7])
	}
	fmt.Println()
	if pr.Description != "" {
		fmt.Println(pr.Description)
	}
}

func prCreate(args []string) {
	fs := flag.NewFlagSet("pr create", flag.ExitOnError)
	title := fs.String("title", "", "PR title (required)")
	body := fs.String("body", "", "PR description (markdown)")
	head := fs.String("head", "", "source branch (default: current branch)")
	base := fs.String("base", "", "target branch (default: repo default)")
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 1 {
		die("expected <owner>/<repo>")
	}
	owner, repo := mustOwnerRepo(fs.Arg(0))
	if *title == "" {
		die("--title required")
	}
	if *head == "" {
		// Don't shell to git here — if user didn't pass --head we don't know
		// they're in a git repo; cleaner to require explicit value.
		die("--head required (source branch)")
	}

	cli := mustCli(*host)
	req := map[string]any{
		"title": *title,
		"body":  *body,
		"head":  *head,
	}
	if *base != "" {
		req["base"] = *base
	}
	var resp struct {
		Number int `json:"number"`
	}
	if err := cli.post(fmt.Sprintf("/api/repos/%s/%s/pulls", owner, repo), req, &resp); err != nil {
		die("%v", err)
	}
	fmt.Printf("Created PR #%d\n", resp.Number)
}

func prMerge(args []string) {
	fs := flag.NewFlagSet("pr merge", flag.ExitOnError)
	style := fs.String("style", "ff", "ff | squash | rebase")
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 2 {
		die("usage: forge pr merge <owner>/<repo> <number>")
	}
	owner, repo := mustOwnerRepo(fs.Arg(0))
	num, err := strconv.Atoi(fs.Arg(1))
	if err != nil {
		die("invalid number: %s", fs.Arg(1))
	}

	cli := mustCli(*host)
	req := map[string]any{"action": "merge", "style": *style}
	var resp struct {
		MergeCommit string `json:"merge_commit"`
		State       string `json:"state"`
	}
	path := fmt.Sprintf("/api/repos/%s/%s/pulls/%d/action", owner, repo, num)
	if err := cli.post(path, req, &resp); err != nil {
		die("%v", err)
	}
	if resp.MergeCommit != "" {
		fmt.Printf("Merged: %s\n", resp.MergeCommit[:7])
	} else {
		fmt.Printf("State: %s\n", resp.State)
	}
}

func mustCli(flagHost string) *httpClient {
	cfg, err := loadConfig()
	if err != nil {
		die("%v", err)
	}
	target, err := resolveHost(flagHost, cfg)
	if err != nil {
		die("%v", err)
	}
	return newHTTPClient(target, credentialFor(cfg, target))
}
