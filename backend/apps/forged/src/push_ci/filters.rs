use std::collections::BTreeMap;

use serde_yaml::Value;

use super::{
    glob::ComponentGlob,
    workflow::{PlanBudget, yaml_string},
};

const MAX_GLOB_BYTES: usize = 512;
const MAX_GLOBS_PER_FILTER: usize = 128;

pub(super) enum TriggerMatch {
    Run,
    Skip,
    NeedsPaths,
}

impl From<bool> for TriggerMatch {
    fn from(matches: bool) -> Self {
        if matches { Self::Run } else { Self::Skip }
    }
}

enum TriggerFilter<'a> {
    Unmatched,
    Unfiltered,
    Filtered(&'a serde_yaml::Mapping),
}

pub(super) struct Triggers<'a>(pub(super) &'a Value);

impl Triggers<'_> {
    pub(super) fn matches_manual(&self) -> Option<bool> {
        let matching = |trigger| matches!(trigger, "manual" | "workflow_dispatch" | "*" | "any");
        match self.0 {
            Value::String(_) => Some(matching(yaml_string(self.0)?)),
            Value::Sequence(triggers) => {
                let events = triggers
                    .iter()
                    .filter(|trigger| trigger.is_string())
                    .map(yaml_string)
                    .collect::<Option<Vec<_>>>()?;
                Some(events.is_empty() || events.into_iter().any(matching))
            }
            Value::Mapping(triggers) => {
                let events = triggers
                    .keys()
                    .map(yaml_string)
                    .collect::<Option<Vec<_>>>()?;
                Some(events.is_empty() || events.into_iter().any(matching))
            }
            _ => Some(false), // Go defaults an absent or non-event `on` to push.
        }
    }

    pub(super) fn matches_push(
        &self,
        reference: &str,
        paths: Option<&[u8]>,
        budget: &mut PlanBudget,
    ) -> Option<TriggerMatch> {
        match self.trigger("push")? {
            TriggerFilter::Unmatched => Some(TriggerMatch::Skip),
            TriggerFilter::Unfiltered => Some(TriggerMatch::Run),
            TriggerFilter::Filtered(filters) => push_matches(filters, reference, paths, budget),
        }
    }

    pub(super) fn matches_pull_request(
        &self,
        action: &str,
        target: &str,
        paths: Option<&[u8]>,
        budget: &mut PlanBudget,
    ) -> Option<TriggerMatch> {
        match self.trigger("pull_request")? {
            TriggerFilter::Unmatched => Some(TriggerMatch::Skip),
            TriggerFilter::Unfiltered => Some(TriggerMatch::Run),
            TriggerFilter::Filtered(filters) => {
                pull_request_matches(filters, action, target, paths, budget)
            }
        }
    }

    fn trigger(&self, event: &str) -> Option<TriggerFilter<'_>> {
        let matches_event = |trigger: &str| trigger == event || matches!(trigger, "*" | "any");
        let from_match = |matches| {
            if matches {
                TriggerFilter::Unfiltered
            } else {
                TriggerFilter::Unmatched
            }
        };
        match self.0 {
            Value::String(_) => Some(from_match(matches_event(yaml_string(self.0)?))),
            Value::Sequence(triggers) => {
                let triggers = triggers
                    .iter()
                    .map(yaml_string)
                    .collect::<Option<Vec<_>>>()?;
                Some(from_match(
                    (triggers.is_empty() && event == "push")
                        || triggers.into_iter().any(matches_event),
                ))
            }
            Value::Mapping(triggers) => {
                let events = triggers
                    .keys()
                    .map(yaml_string)
                    .collect::<Option<Vec<_>>>()?;
                if triggers.is_empty() {
                    return Some(from_match(event == "push"));
                }
                if !events.into_iter().any(matches_event) {
                    return Some(TriggerFilter::Unmatched);
                }
                match triggers.get(event) {
                    None | Some(Value::Null) => Some(TriggerFilter::Unfiltered),
                    Some(Value::Mapping(filters)) => Some(TriggerFilter::Filtered(filters)),
                    _ => Some(TriggerFilter::Unmatched),
                }
            }
            Value::Tagged(_) => None,
            _ => Some(from_match(event == "push")),
        }
    }
}

fn push_matches(
    filters: &serde_yaml::Mapping,
    reference: &str,
    paths: Option<&[u8]>,
    budget: &mut PlanBudget,
) -> Option<TriggerMatch> {
    let mut patterns = BTreeMap::new();
    let tag = reference.strip_prefix("refs/tags/");
    for (key, values) in filters {
        let key = yaml_string(key)?;
        match key {
            "paths" | "paths-ignore" if tag.is_some() => continue,
            "branches" | "branches-ignore" | "tags" | "tags-ignore" | "paths" | "paths-ignore" => {}
            _ => return None,
        }
        patterns.insert(
            key,
            parse_patterns(values, !key.ends_with("-ignore"), budget)?,
        );
    }

    let (include, exclude, other_include, other_exclude, name) = if let Some(name) = tag {
        ("tags", "tags-ignore", "branches", "branches-ignore", name)
    } else {
        (
            "branches",
            "branches-ignore",
            "tags",
            "tags-ignore",
            reference.strip_prefix("refs/heads/").unwrap_or(reference),
        )
    };
    let included = patterns.get(include);
    let excluded = patterns.get(exclude);
    if included.is_none()
        && excluded.is_none()
        && (patterns.contains_key(other_include) || patterns.contains_key(other_exclude))
    {
        return Some(TriggerMatch::Skip);
    }
    if !matches_filters([name.as_bytes()], included, excluded, budget)? {
        return Some(TriggerMatch::Skip);
    }
    match_paths(&patterns, paths, budget)
}

fn pull_request_matches(
    filters: &serde_yaml::Mapping,
    action: &str,
    target: &str,
    paths: Option<&[u8]>,
    budget: &mut PlanBudget,
) -> Option<TriggerMatch> {
    let mut patterns = BTreeMap::new();
    let mut matches_action = true;
    for (key, values) in filters {
        let key = yaml_string(key)?;
        match key {
            "types" => matches_action = filter_strings(values)?.contains(&action),
            "branches" | "branches-ignore" | "paths" | "paths-ignore" => {
                patterns.insert(key, parse_patterns(values, true, budget)?);
            }
            _ => return None,
        }
    }
    if !matches_action
        || !matches_filters(
            [target.as_bytes()],
            patterns.get("branches"),
            patterns.get("branches-ignore"),
            budget,
        )?
    {
        return Some(TriggerMatch::Skip);
    }
    match_paths(&patterns, paths, budget)
}

fn match_paths(
    patterns: &BTreeMap<&str, Patterns>,
    paths: Option<&[u8]>,
    budget: &mut PlanBudget,
) -> Option<TriggerMatch> {
    let included = patterns.get("paths");
    let excluded = patterns.get("paths-ignore");
    if included.is_none() && excluded.is_none() {
        return Some(TriggerMatch::Run);
    }
    let Some(paths) = paths else {
        return Some(TriggerMatch::NeedsPaths);
    };
    matches_filters(
        paths
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty()),
        included,
        excluded,
        budget,
    )
    .map(TriggerMatch::from)
}

fn filter_strings(values: &Value) -> Option<Vec<&str>> {
    let values = values.as_sequence()?;
    if values.is_empty() {
        return None;
    }
    values
        .iter()
        .map(|value| yaml_string(value).filter(|value| !value.is_empty()))
        .collect()
}

type Patterns = Vec<(bool, Vec<GlobPart>)>;

fn parse_patterns(
    values: &Value,
    allow_negation: bool,
    budget: &mut PlanBudget,
) -> Option<Patterns> {
    let values = filter_strings(values)?;
    if values.len() > MAX_GLOBS_PER_FILTER {
        return None;
    }
    values
        .into_iter()
        .map(|text| {
            let (glob, negated) = match text.strip_prefix('!') {
                Some(glob) if allow_negation => (glob, true),
                Some(_) => return None,
                None => (text, false),
            };
            budget.record_filter_work(128 + glob.len())?;
            Some((negated, parse_glob(glob)?))
        })
        .collect()
}

fn matches_filters<'a>(
    names: impl IntoIterator<Item = &'a [u8]>,
    include: Option<&Patterns>,
    exclude: Option<&Patterns>,
    budget: &mut PlanBudget,
) -> Option<bool> {
    if include.is_none() && exclude.is_none() {
        return Some(true);
    }
    let components = include
        .into_iter()
        .chain(exclude)
        .flatten()
        .map(|(_, glob)| glob.len())
        .sum::<usize>();
    for name in names {
        budget.record_filter_work((name.len() + 1).checked_mul(components)?)?;
        if let Some(patterns) = include
            && !match_patterns(name, patterns, budget)?
        {
            continue;
        }
        if let Some(patterns) = exclude
            && match_patterns(name, patterns, budget)?
        {
            continue;
        }
        return Some(true);
    }
    Some(false)
}

enum GlobPart {
    Recursive,
    Component(ComponentGlob),
}

fn parse_glob(pattern: &str) -> Option<Vec<GlobPart>> {
    if pattern.is_empty() || pattern.len() > MAX_GLOB_BYTES {
        return None;
    }
    pattern
        .split('/')
        .map(|part| {
            if part == "**" {
                Some(GlobPart::Recursive)
            } else {
                ComponentGlob::parse(part).map(GlobPart::Component)
            }
        })
        .collect()
}

fn match_patterns(
    name: &[u8],
    patterns: &[(bool, Vec<GlobPart>)],
    budget: &mut PlanBudget,
) -> Option<bool> {
    let name_parts = name.split(|byte| *byte == b'/').collect::<Vec<_>>();
    let mut matched = false;
    let mut matches = vec![false; name_parts.len() + 1];
    for (negative, pattern) in patterns {
        matches.fill(false);
        matches[0] = true;
        for part in pattern {
            match part {
                GlobPart::Recursive => {
                    for index in 1..matches.len() {
                        matches[index] |= matches[index - 1];
                    }
                }
                GlobPart::Component(component) => {
                    for index in (1..matches.len()).rev() {
                        matches[index] = matches[index - 1]
                            && component.matches(name_parts[index - 1], budget)?;
                    }
                    matches[0] = false;
                }
            }
        }
        if matches[name_parts.len()] {
            matched = !negative;
        }
    }
    Some(matched)
}
