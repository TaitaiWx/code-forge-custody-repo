package ci

import (
	"errors"
	"regexp"
	"strconv"
	"strings"
)

const maxConditionLength = 1024

const conditionReference = "(?:github\\.[a-z_0-9]+|env\\.[A-Za-z_][A-Za-z0-9_]*|steps\\.[A-Za-z0-9_-]+\\.outputs\\.cache-hit)"
const conditionLiteral = "(?:'(?:[^']|'')*'|\"(?:[^\"\\\\]|\\\\.)*\"|(?i:true|false))"

var (
	errInvalidCondition = errors.New("invalid or unsupported step condition")
	referenceCondition  = regexp.MustCompile("^" + conditionReference + "$")
	comparisonCondition = regexp.MustCompile("^(" + conditionReference + ")\\s*(==|!=)\\s*(" + conditionLiteral + ")$")
)

type conditionContext struct {
	github            GithubContext
	env               map[string]string
	failed            bool
	declaredCacheHits map[string]bool
}

// EvalIf evaluates Forge's supported step conditions. Invalid conditions are
// configuration errors so they cannot silently execute a gated step.
func EvalIf(expression string, github GithubContext, env map[string]string, lastStepFailed bool) (bool, error) {
	return (conditionContext{github: github, env: env, failed: lastStepFailed}).evaluateExpression(expression)
}

func (c conditionContext) evaluateExpression(expression string) (bool, error) {
	expr := strings.TrimSpace(expression)
	if expr == "" {
		return true, nil
	}
	if len(expr) > maxConditionLength {
		return false, errInvalidCondition
	}
	if inner, wrapped := strings.CutPrefix(expr, "${{"); wrapped {
		var closed bool
		inner, closed = strings.CutSuffix(inner, "}}")
		if !closed {
			return false, errInvalidCondition
		}
		expr = inner
	}
	return c.evaluate(expr)
}

func (c conditionContext) evaluate(expr string) (bool, error) {
	expr = strings.TrimSpace(expr)
	for _, op := range []string{"||", "&&"} {
		index, err := conditionOperator(expr, op)
		if err != nil {
			return false, err
		}
		if index >= 0 {
			left, err := c.evaluate(expr[:index])
			if err != nil {
				return false, err
			}
			right, err := c.evaluate(expr[index+2:])
			if op == "||" {
				return left || right, err
			}
			return left && right, err
		}
	}
	if strings.HasPrefix(expr, "(") && strings.HasSuffix(expr, ")") {
		return c.evaluate(expr[1 : len(expr)-1])
	}
	if inner, negated := strings.CutPrefix(expr, "!"); negated {
		if comparisonCondition.MatchString(strings.TrimSpace(inner)) {
			return false, errInvalidCondition
		}
		value, err := c.evaluate(inner)
		return !value, err
	}
	switch strings.ToLower(expr) {
	case "true", "always()":
		return true, nil
	case "false", "canceled()":
		return false, nil
	case "success()":
		return !c.failed, nil
	case "failure()":
		return c.failed, nil
	}
	if match := comparisonCondition.FindStringSubmatch(expr); match != nil {
		left, err := c.reference(match[1])
		if err != nil {
			return false, err
		}
		right := match[3]
		switch right[0] {
		case '\'':
			right = strings.ReplaceAll(right[1:len(right)-1], "''", "'")
		case '"':
			right, err = strconv.Unquote(right)
			if err != nil {
				return false, errInvalidCondition
			}
		default:
			right = strings.ToLower(right)
		}
		return (left == right) == (match[2] == "=="), nil
	}
	if referenceCondition.MatchString(expr) {
		value, err := c.reference(expr)
		if strings.HasPrefix(expr, "steps.") {
			return value == "true", err
		}
		return value != "", err
	}
	return false, errInvalidCondition
}

func (c conditionContext) reference(key string) (string, error) {
	if name, ok := strings.CutPrefix(key, "env."); ok {
		return c.env[name], nil
	}
	if strings.HasPrefix(key, "steps.") {
		if c.declaredCacheHits != nil && !c.declaredCacheHits[key] {
			return "", errInvalidCondition
		}
		return c.github.StepOutputs[key], nil
	}
	switch key {
	case "github.event_name":
		return c.github.EventName, nil
	case "github.ref":
		return c.github.Ref, nil
	case "github.ref_name":
		return c.github.RefName, nil
	case "github.sha":
		return c.github.SHA, nil
	case "github.repository":
		return c.github.Repository, nil
	case "github.actor":
		return c.github.Actor, nil
	case "github.run_id":
		return strconv.FormatInt(c.github.RunID, 10), nil
	case "github.run_number":
		return strconv.FormatInt(c.github.RunNumber, 10), nil
	case "github.workflow":
		return c.github.Workflow, nil
	case "github.job":
		return c.github.Job, nil
	default:
		return "", errInvalidCondition
	}
}

type stepConditionGroup struct {
	expression string
}

// StepConditions retains the condition outcome for each composite invocation.
type StepConditions struct {
	groups map[*stepConditionGroup]bool
}

func (c *StepConditions) Evaluate(step Step, cache *WorkflowCache, github GithubContext, env map[string]string, failed bool) (bool, error) {
	group := step.conditionGroup
	if group == nil {
		return cache.EvalIf(step.If, github, env, failed)
	}
	if allowed, ok := c.groups[group]; ok {
		return allowed, nil
	}
	allowed, err := cache.EvalIf(group.expression, github, env, failed)
	if err != nil {
		return false, err
	}
	if c.groups == nil {
		c.groups = make(map[*stepConditionGroup]bool)
	}
	c.groups[group] = allowed
	return allowed, nil
}

// conditionOperator finds the first unquoted operator outside parentheses.
func conditionOperator(expr, operator string) (int, error) {
	index, depth := -1, 0
	var quote byte
	for i := 0; i < len(expr); i++ {
		char := expr[i]
		if quote != 0 {
			switch {
			case quote == '"' && char == '\\':
				i++
			case quote == '\'' && char == '\'' && i+1 < len(expr) && expr[i+1] == '\'':
				i++
			case char == quote:
				quote = 0
			}
			continue
		}
		if index == -1 && depth == 0 && strings.HasPrefix(expr[i:], operator) {
			index = i
		}
		switch char {
		case '\'', '"':
			quote = char
		case '(':
			depth++
		case ')':
			depth--
			if depth < 0 {
				return -1, errInvalidCondition
			}
		}
	}
	if depth != 0 || quote != 0 {
		return -1, errInvalidCondition
	}
	return index, nil
}
