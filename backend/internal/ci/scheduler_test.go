package ci

import (
	"strings"
	"testing"
	"time"
)

// Direct UT for the CI scheduler primitives:
// - extractSchedules: parse the workflow's `on: schedule:` form
// - cronMatches: 5-field cron expression matching
// - cronAtomMatches: individual atom matching (with ranges, steps,
//   wildcards, single values)
// - atoi: the local non-negative atoi
// - CandidateWorkflowPaths: workflow file discovery
//
// The scheduler loop itself (`StartScheduler` / `runSchedulerOnce` /
// `checkRepoSchedule`) reaches into git + store with goroutines + a
// 60-second tick; covered by the integration suite. Here we lock in
// the pure-function contract.

// ---------------- CandidateWorkflowPaths ----------------

func TestCandidateWorkflowPaths_AlwaysIncludesForgeNative(t *testing.T) {
	got := CandidateWorkflowPaths(nil)
	if len(got) == 0 || got[0] != ".forge/workflow.yaml" {
		t.Errorf("first path must be .forge/workflow.yaml: %v", got)
	}
	if got[1] != ".forge/workflow.yml" {
		t.Errorf("second path must be .forge/workflow.yml: %v", got)
	}
}

func TestCandidateWorkflowPaths_AppendsGithubWorkflowFiles(t *testing.T) {
	got := CandidateWorkflowPaths([]string{"ci.yml", "release.yaml", "README.md"})
	// README must NOT appear (it's not a workflow extension).
	for _, p := range got {
		if strings.HasSuffix(p, "README.md") {
			t.Errorf("README leaked into candidates: %v", got)
		}
	}
	// ci.yml and release.yaml must appear under .github/workflows/.
	var sawCI, sawRelease bool
	for _, p := range got {
		switch p {
		case ".github/workflows/ci.yml":
			sawCI = true
		case ".github/workflows/release.yaml":
			sawRelease = true
		}
	}
	if !sawCI || !sawRelease {
		t.Errorf("missing workflow files: %v", got)
	}
}

func TestCandidateWorkflowPaths_CaseInsensitiveExtension(t *testing.T) {
	got := CandidateWorkflowPaths([]string{"ci.YML", "build.YAML"})
	var sawCI, sawBuild bool
	for _, p := range got {
		if p == ".github/workflows/ci.YML" {
			sawCI = true
		}
		if p == ".github/workflows/build.YAML" {
			sawBuild = true
		}
	}
	if !sawCI || !sawBuild {
		t.Errorf("uppercase extensions not recognized: %v", got)
	}
}

// ---------------- extractSchedules ----------------

func TestExtractSchedules_NilReturnsNil(t *testing.T) {
	if got := extractSchedules(nil); got != nil {
		t.Errorf("nil: got %v", got)
	}
}

func TestExtractSchedules_NoScheduleKey(t *testing.T) {
	on := map[string]any{"push": map[string]any{}}
	if got := extractSchedules(on); got != nil {
		t.Errorf("no schedule key: got %v", got)
	}
}

func TestExtractSchedules_ArrayForm(t *testing.T) {
	on := map[string]any{
		"schedule": []any{
			map[string]any{"cron": "*/5 * * * *"},
			map[string]any{"cron": "0 * * * *"},
		},
	}
	got := extractSchedules(on)
	if len(got) != 2 || got[0] != "*/5 * * * *" || got[1] != "0 * * * *" {
		t.Errorf("array form: %v", got)
	}
}

func TestExtractSchedules_SingleMapForm(t *testing.T) {
	on := map[string]any{
		"schedule": map[string]any{"cron": "0 0 * * *"},
	}
	got := extractSchedules(on)
	if len(got) != 1 || got[0] != "0 0 * * *" {
		t.Errorf("single map form: %v", got)
	}
}

func TestExtractSchedules_IgnoresMalformedEntries(t *testing.T) {
	on := map[string]any{
		"schedule": []any{
			"not a map",                                            // string entry — skipped
			map[string]any{"cron": "0 9 * * 1"},                    // valid
			map[string]any{"not-cron": "*/15 * * * *"},             // missing key
			map[string]any{"cron": 123},                            // non-string — skipped
		},
	}
	got := extractSchedules(on)
	if len(got) != 1 || got[0] != "0 9 * * 1" {
		t.Errorf("filtered: %v", got)
	}
}

// ---------------- cronMatches ----------------

// Match a specific minute.
func TestCronMatches_ExactMinute(t *testing.T) {
	// 2026-01-01 12:30:00 → "30 12 * * *" matches; "29 12 * * *" doesn't.
	moment := time.Date(2026, 1, 1, 12, 30, 0, 0, time.UTC)
	if !cronMatches("30 12 * * *", moment) {
		t.Error("expected match")
	}
	if cronMatches("29 12 * * *", moment) {
		t.Error("unexpected match")
	}
}

// Wildcard fields match any value.
func TestCronMatches_AllWildcards(t *testing.T) {
	moment := time.Date(2026, 7, 4, 9, 17, 0, 0, time.UTC)
	if !cronMatches("* * * * *", moment) {
		t.Error("'* * * * *' should always match")
	}
}

// Step: */5 matches minutes 0, 5, 10, 15, ...
func TestCronMatches_StepMinute(t *testing.T) {
	at0 := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	at5 := time.Date(2026, 1, 1, 0, 5, 0, 0, time.UTC)
	at6 := time.Date(2026, 1, 1, 0, 6, 0, 0, time.UTC)
	if !cronMatches("*/5 * * * *", at0) {
		t.Error("*/5 should match minute 0")
	}
	if !cronMatches("*/5 * * * *", at5) {
		t.Error("*/5 should match minute 5")
	}
	if cronMatches("*/5 * * * *", at6) {
		t.Error("*/5 should NOT match minute 6")
	}
}

// Range: 0-3 matches 0,1,2,3 only.
func TestCronMatches_RangeMinute(t *testing.T) {
	at1 := time.Date(2026, 1, 1, 0, 1, 0, 0, time.UTC)
	at4 := time.Date(2026, 1, 1, 0, 4, 0, 0, time.UTC)
	if !cronMatches("0-3 * * * *", at1) {
		t.Error("0-3 should match minute 1")
	}
	if cronMatches("0-3 * * * *", at4) {
		t.Error("0-3 should NOT match minute 4")
	}
}

// Comma list: 5,10,15.
func TestCronMatches_CommaList(t *testing.T) {
	at5 := time.Date(2026, 1, 1, 0, 5, 0, 0, time.UTC)
	at7 := time.Date(2026, 1, 1, 0, 7, 0, 0, time.UTC)
	if !cronMatches("5,10,15 * * * *", at5) {
		t.Error("5,10,15 should match minute 5")
	}
	if cronMatches("5,10,15 * * * *", at7) {
		t.Error("5,10,15 should NOT match minute 7")
	}
}

// Bad number of fields → false (defensive).
func TestCronMatches_WrongNumberOfFields(t *testing.T) {
	moment := time.Now()
	if cronMatches("* * *", moment) {
		t.Error("3-field cron should not match")
	}
	if cronMatches("* * * * * *", moment) {
		t.Error("6-field cron should not match")
	}
	if cronMatches("", moment) {
		t.Error("empty should not match")
	}
}

// Hour-of-day match.
func TestCronMatches_HourOnly(t *testing.T) {
	at9 := time.Date(2026, 1, 1, 9, 0, 0, 0, time.UTC)
	at10 := time.Date(2026, 1, 1, 10, 0, 0, 0, time.UTC)
	if !cronMatches("0 9 * * *", at9) {
		t.Error("9am should match")
	}
	if cronMatches("0 9 * * *", at10) {
		t.Error("10am should not match")
	}
}

// Day-of-week match: Monday (weekday=1).
func TestCronMatches_DayOfWeek(t *testing.T) {
	// 2026-01-05 is a Monday.
	mon := time.Date(2026, 1, 5, 0, 0, 0, 0, time.UTC)
	if mon.Weekday() != time.Monday {
		t.Skip("calendar drifted; pick a new Monday")
	}
	if !cronMatches("0 0 * * 1", mon) {
		t.Error("Mon should match")
	}
	// Tuesday.
	tue := time.Date(2026, 1, 6, 0, 0, 0, 0, time.UTC)
	if cronMatches("0 0 * * 1", tue) {
		t.Error("Tue should NOT match")
	}
}

// ---------------- cronAtomMatches edge cases ----------------

func TestCronAtomMatches_InvalidStep(t *testing.T) {
	if cronAtomMatches("*/0", 0, 0, 59) {
		t.Error("step 0 must reject")
	}
	if cronAtomMatches("*/abc", 0, 0, 59) {
		t.Error("non-numeric step must reject")
	}
}

func TestCronAtomMatches_RangeOutOfBounds(t *testing.T) {
	if cronAtomMatches("60-70", 65, 0, 59) {
		t.Error("range above max must reject")
	}
	if cronAtomMatches("5-2", 3, 0, 59) {
		t.Error("inverted range must reject")
	}
}

func TestCronAtomMatches_SingleValue(t *testing.T) {
	if !cronAtomMatches("5", 5, 0, 59) {
		t.Error("single matches own value")
	}
	if cronAtomMatches("5", 6, 0, 59) {
		t.Error("single must not match other values")
	}
	if cronAtomMatches("60", 60, 0, 59) {
		t.Error("single above max must reject")
	}
}

func TestCronAtomMatches_NonNumeric(t *testing.T) {
	if cronAtomMatches("abc", 0, 0, 59) {
		t.Error("non-numeric atom must reject")
	}
}

// ---------------- atoi helper ----------------

func TestAtoi_PositiveNumber(t *testing.T) {
	got, err := atoi("42")
	if err != nil || got != 42 {
		t.Errorf("got %d %v", got, err)
	}
}

func TestAtoi_RejectsEmpty(t *testing.T) {
	if _, err := atoi(""); err == nil {
		t.Error("empty must error")
	}
}

func TestAtoi_RejectsNegativeSign(t *testing.T) {
	// The atoi helper is non-negative; "-5" should error on the dash.
	if _, err := atoi("-5"); err == nil {
		t.Error("dash should error")
	}
}

func TestAtoi_RejectsLetters(t *testing.T) {
	if _, err := atoi("12a"); err == nil {
		t.Error("trailing letter must error")
	}
}

// ---------------- strErr (the package-local error type) ----------------

func TestStrErr_ErrorMethod(t *testing.T) {
	e := strErr("test message")
	if e.Error() != "test message" {
		t.Errorf("Error() = %q", e.Error())
	}
}
