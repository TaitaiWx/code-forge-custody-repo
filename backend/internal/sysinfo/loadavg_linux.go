//go:build linux

package sysinfo

import (
	"fmt"
	"os"
)

func loadavg() (float64, float64, float64, bool) {
	b, err := os.ReadFile("/proc/loadavg")
	if err != nil {
		return 0, 0, 0, false
	}
	var l1, l5, l15 float64
	if _, err := fmt.Sscanf(string(b), "%f %f %f", &l1, &l5, &l15); err != nil {
		return 0, 0, 0, false
	}
	return l1, l5, l15, true
}
