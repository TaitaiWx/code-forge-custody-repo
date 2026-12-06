//go:build darwin

package sysinfo

import (
	"os/exec"
	"strconv"
	"strings"
)

// loadavg parses `sysctl -n vm.loadavg` → "{ 1.23 1.45 1.67 }".
func loadavg() (float64, float64, float64, bool) {
	out, err := exec.Command("sysctl", "-n", "vm.loadavg").Output()
	if err != nil {
		return 0, 0, 0, false
	}
	s := strings.TrimSpace(string(out))
	s = strings.TrimPrefix(s, "{")
	s = strings.TrimSuffix(s, "}")
	parts := strings.Fields(s)
	if len(parts) < 3 {
		return 0, 0, 0, false
	}
	l1, e1 := strconv.ParseFloat(parts[0], 64)
	l5, e2 := strconv.ParseFloat(parts[1], 64)
	l15, e3 := strconv.ParseFloat(parts[2], 64)
	if e1 != nil || e2 != nil || e3 != nil {
		return 0, 0, 0, false
	}
	return l1, l5, l15, true
}
