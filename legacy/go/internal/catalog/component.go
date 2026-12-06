// Package catalog reads repository-maintained software component descriptors.
package catalog

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"regexp"
	"strings"

	"gopkg.in/yaml.v3"
)

const Path = "catalog-info.yaml"
const MaxDescriptorBytes = 32 * 1024

type Component struct {
	Name        string `json:"name"`
	Title       string `json:"title,omitempty"`
	Description string `json:"description,omitempty"`
	Type        string `json:"type"`
	Lifecycle   string `json:"lifecycle"`
	Owner       string `json:"owner"`
	System      string `json:"system,omitempty"`
}

type descriptor struct {
	APIVersion string `yaml:"apiVersion"`
	Kind       string `yaml:"kind"`
	Metadata   struct {
		Name        string `yaml:"name"`
		Title       string `yaml:"title,omitempty"`
		Description string `yaml:"description,omitempty"`
	} `yaml:"metadata"`
	Spec struct {
		Type      string `yaml:"type"`
		Lifecycle string `yaml:"lifecycle"`
		Owner     string `yaml:"owner"`
		System    string `yaml:"system,omitempty"`
	} `yaml:"spec"`
}

// BootstrapFiles gives a new service a descriptor, a README and a CI check
// that runs on either a pushed branch or a pull request.
func BootstrapFiles(name, owner string) (map[string]string, error) {
	var d descriptor
	d.APIVersion = "backstage.io/v1alpha1"
	d.Kind = "Component"
	d.Metadata.Name = name
	d.Spec.Type = "service"
	d.Spec.Lifecycle = "experimental"
	d.Spec.Owner = owner
	manifest, err := yaml.Marshal(d)
	if err != nil {
		return nil, err
	}
	if _, err := Parse(manifest); err != nil {
		return nil, err
	}
	return map[string]string{
		Path:        string(manifest),
		"README.md": "# " + name + "\n\nService ownership and lifecycle are recorded in `catalog-info.yaml`. Update the descriptor and workflow as the service evolves.\n",
		".forge/workflow.yaml": `name: Service checks
on: [push, pull_request]
jobs:
  catalog:
    image: alpine:3.24
    steps:
      - name: Check that the catalog descriptor is present
        run: test -s catalog-info.yaml
`,
	}, nil
}

var identifier = regexp.MustCompile(`^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,61}[A-Za-z0-9])?$`)
var entityReference = regexp.MustCompile(`^(?:[A-Za-z][A-Za-z0-9]*:)?(?:[A-Za-z0-9][A-Za-z0-9._-]{0,62}/)?[A-Za-z0-9][A-Za-z0-9._-]{0,62}$`)

// Parse accepts one Backstage Component descriptor. Only descriptive fields
// are used. Other fields stay inert, including annotations and substitutions.
func Parse(data []byte) (*Component, error) {
	if len(data) > MaxDescriptorBytes {
		return nil, errors.New("catalog-info.yaml exceeds 32 KiB")
	}
	decoder := yaml.NewDecoder(bytes.NewReader(data))
	var d descriptor
	if err := decoder.Decode(&d); err != nil {
		return nil, errors.New("catalog-info.yaml must contain a valid YAML component")
	}
	if err := decoder.Decode(new(yaml.Node)); !errors.Is(err, io.EOF) {
		return nil, errors.New("catalog-info.yaml must contain one YAML document")
	}
	if d.APIVersion != "backstage.io/v1alpha1" || d.Kind != "Component" {
		return nil, errors.New("catalog-info.yaml requires a backstage.io/v1alpha1 Component")
	}
	for _, field := range []struct{ name, value string }{
		{"metadata.name", d.Metadata.Name}, {"spec.type", d.Spec.Type}, {"spec.lifecycle", d.Spec.Lifecycle},
	} {
		if !identifier.MatchString(field.value) {
			return nil, fmt.Errorf("%s must be a valid catalog name", field.name)
		}
	}
	if !entityReference.MatchString(d.Spec.Owner) || len(d.Spec.Owner) > 160 {
		return nil, errors.New("spec.owner must be a valid entity reference")
	}
	if d.Spec.System != "" && (!entityReference.MatchString(d.Spec.System) || len(d.Spec.System) > 160) {
		return nil, errors.New("spec.system must be a valid entity reference")
	}
	title := strings.TrimSpace(d.Metadata.Title)
	description := strings.TrimSpace(d.Metadata.Description)
	if len(title) > 160 || len(description) > 2000 {
		return nil, errors.New("catalog title or description is too long")
	}
	return &Component{
		Name: d.Metadata.Name, Title: title, Description: description,
		Type: d.Spec.Type, Lifecycle: d.Spec.Lifecycle, Owner: d.Spec.Owner, System: d.Spec.System,
	}, nil
}
