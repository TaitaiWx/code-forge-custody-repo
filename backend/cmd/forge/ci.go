package main

import (
	"flag"
	"fmt"
	"os"
)

func cmdCI(args []string) {
	if len(args) == 0 {
		fmt.Fprintln(os.Stderr, "USAGE: forge ci <status|jobs> ...")
		os.Exit(2)
	}
	switch args[0] {
	case "status":
		ciStatus(args[1:])
	case "jobs":
		ciJobs(args[1:])
	default:
		fmt.Fprintf(os.Stderr, "unknown ci command: %s\n", args[0])
		os.Exit(2)
	}
}

func ciStatus(args []string) {
	fs := flag.NewFlagSet("ci status", flag.ExitOnError)
	ref := fs.String("ref", "", "branch / tag / SHA (default: most recent pipeline)")
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 1 {
		die("expected <owner>/<repo>")
	}
	owner, repo := mustOwnerRepo(fs.Arg(0))

	cli := mustCli(*host)
	var pipelines []struct {
		ID        int64  `json:"id"`
		Status    string `json:"status"`
		Ref       string `json:"ref"`
		CommitSHA string `json:"commit_sha"`
		Trigger   string `json:"trigger"`
		CreatedAt string `json:"created_at"`
	}
	path := fmt.Sprintf("/api/repos/%s/%s/pipelines", owner, repo)
	if *ref != "" {
		path += "?ref=" + *ref
	}
	if err := cli.get(path, &pipelines); err != nil {
		die("%v", err)
	}
	if len(pipelines) == 0 {
		fmt.Fprintln(os.Stderr, "(no pipelines)")
		return
	}
	// Show the 10 most recent.
	limit := len(pipelines)
	if limit > 10 {
		limit = 10
	}
	for _, p := range pipelines[:limit] {
		sha := p.CommitSHA
		if len(sha) > 7 {
			sha = sha[:7]
		}
		fmt.Printf("#%-5d  %-9s  %-12s  %s  %s\n", p.ID, p.Status, p.Ref, sha, p.CreatedAt)
	}
}

func ciJobs(args []string) {
	fs := flag.NewFlagSet("ci jobs", flag.ExitOnError)
	host := fs.String("host", "", "override host")
	_ = fs.Parse(args)
	if fs.NArg() < 2 {
		die("usage: forge ci jobs <owner>/<repo> <pipeline-id>")
	}
	owner, repo := mustOwnerRepo(fs.Arg(0))
	pid := fs.Arg(1)

	cli := mustCli(*host)
	var jobs []struct {
		ID       int64  `json:"id"`
		Name     string `json:"name"`
		Status   string `json:"status"`
		ExitCode int    `json:"exit_code"`
		Image    string `json:"image"`
	}
	path := fmt.Sprintf("/api/repos/%s/%s/pipelines/%s/jobs", owner, repo, pid)
	if err := cli.get(path, &jobs); err != nil {
		die("%v", err)
	}
	for _, j := range jobs {
		exit := ""
		if j.Status == "failure" || j.Status == "success" {
			exit = fmt.Sprintf(" (exit %d)", j.ExitCode)
		}
		fmt.Printf("#%-5d  %-12s  %-20s  %s%s\n", j.ID, j.Status, j.Image, j.Name, exit)
	}
}
