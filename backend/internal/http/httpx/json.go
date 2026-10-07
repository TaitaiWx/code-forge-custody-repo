package httpx

import (
	"encoding/json"
	"net/http"
	"reflect"
	"strings"
)

type errorBody struct {
	Error string `json:"error"`
}

func WriteJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(emptyNilSlices(body))
}

// emptyNilSlices makes list responses encode as [] instead of null. A nil
// Go slice marshals to JSON null, which clients iterating the result (the
// web UI's .map / .length) crash on. It covers the shapes handlers
// actually return: a bare slice, a map[string]any envelope such as
// {"items": ...}, and a struct (or pointer to one) with slice fields.
// Deeper nesting is left alone; store list functions return non-nil
// slices on their own.
func emptyNilSlices(body any) any {
	if body == nil {
		return body
	}
	v := reflect.ValueOf(body)
	switch v.Kind() {
	case reflect.Slice:
		if v.IsNil() {
			return reflect.MakeSlice(v.Type(), 0, 0).Interface()
		}
	case reflect.Map:
		m, ok := body.(map[string]any)
		if !ok {
			return body
		}
		var out map[string]any
		for k, val := range m {
			if fixed, changed := emptyNilSlice(val); changed {
				if out == nil {
					out = make(map[string]any, len(m))
					for k2, v2 := range m {
						out[k2] = v2
					}
				}
				out[k] = fixed
			}
		}
		if out != nil {
			return out
		}
	case reflect.Pointer:
		if !v.IsNil() && v.Elem().Kind() == reflect.Struct {
			if cp, changed := structWithEmptySlices(v.Elem()); changed {
				return cp.Addr().Interface()
			}
		}
	case reflect.Struct:
		if cp, changed := structWithEmptySlices(v); changed {
			return cp.Interface()
		}
	}
	return body
}

func emptyNilSlice(val any) (any, bool) {
	if val == nil {
		return val, false
	}
	rv := reflect.ValueOf(val)
	if rv.Kind() == reflect.Slice && rv.IsNil() {
		return reflect.MakeSlice(rv.Type(), 0, 0).Interface(), true
	}
	return val, false
}

// structWithEmptySlices returns an addressable copy of the struct value with
// nil slice fields (exported, JSON-visible, not omitempty) replaced by
// empty slices. The caller's value is never mutated.
func structWithEmptySlices(v reflect.Value) (reflect.Value, bool) {
	t := v.Type()
	var cp reflect.Value
	for i := 0; i < t.NumField(); i++ {
		f := t.Field(i)
		if !f.IsExported() || f.Type.Kind() != reflect.Slice || !v.Field(i).IsNil() {
			continue
		}
		tag := f.Tag.Get("json")
		if tag == "-" || hasOmitEmpty(tag) {
			continue
		}
		if !cp.IsValid() {
			cp = reflect.New(t).Elem()
			cp.Set(v)
		}
		cp.Field(i).Set(reflect.MakeSlice(f.Type, 0, 0))
	}
	if !cp.IsValid() {
		return v, false
	}
	return cp, true
}

func hasOmitEmpty(tag string) bool {
	_, opts, _ := strings.Cut(tag, ",")
	return strings.Contains(","+opts+",", ",omitempty,")
}

func WriteError(w http.ResponseWriter, status int, msg string) {
	WriteJSON(w, status, errorBody{Error: msg})
}
