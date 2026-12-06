package httpx

import (
	"bytes"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestWriteJSON_NilSlicesEncodeAsEmptyArrays(t *testing.T) {
	t.Parallel()
	type resp struct {
		Items []string `json:"items"`
		Opt   []string `json:"opt,omitempty"`
		Name  string   `json:"name"`
	}
	var nilSlice []int
	cases := []struct {
		name string
		body any
		want string
	}{
		{"bare nil slice", nilSlice, `[]`},
		{"map envelope", map[string]any{"items": nilSlice, "total": 0}, `{"items":[],"total":0}`},
		{"struct", resp{Name: "x"}, `{"items":[],"name":"x"}`},
		{"struct pointer", &resp{Name: "x"}, `{"items":[],"name":"x"}`},
		{"non-nil untouched", []int{1}, `[1]`},
		{"nil body", nil, `null`},
	}
	for _, c := range cases {
		rr := httptest.NewRecorder()
		WriteJSON(rr, http.StatusOK, c.body)
		if got := string(bytes.TrimSpace(rr.Body.Bytes())); got != c.want {
			t.Errorf("%s: got %s, want %s", c.name, got, c.want)
		}
	}
}
