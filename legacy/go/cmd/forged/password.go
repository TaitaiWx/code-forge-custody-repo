package main

import (
	"bufio"
	"fmt"
	"os"
	"strings"

	"golang.org/x/term"
)

func promptPassword(prompt string) (string, error) {
	if term.IsTerminal(int(os.Stdin.Fd())) {
		fmt.Fprint(os.Stderr, prompt)
		b, err := term.ReadPassword(int(os.Stdin.Fd()))
		fmt.Fprintln(os.Stderr)
		if err != nil {
			return "", err
		}
		pw := strings.TrimSpace(string(b))
		if len(pw) < 8 {
			return "", fmt.Errorf("password must be at least 8 characters")
		}
		return pw, nil
	}
	r := bufio.NewReader(os.Stdin)
	line, err := r.ReadString('\n')
	if err != nil {
		return "", err
	}
	pw := strings.TrimSpace(line)
	if len(pw) < 8 {
		return "", fmt.Errorf("password must be at least 8 characters")
	}
	return pw, nil
}
