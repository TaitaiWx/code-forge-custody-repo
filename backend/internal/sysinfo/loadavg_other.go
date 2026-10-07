//go:build !linux && !darwin

package sysinfo

func loadavg() (float64, float64, float64, bool) {
	return 0, 0, 0, false
}
