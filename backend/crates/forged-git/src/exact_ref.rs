use crate::journal::{valid_object_id, valid_ref_name, zero_oid};
use anyhow::{Result, ensure};
use std::process::Output;

pub(crate) const FORMAT: &str = "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(symref)";

pub(crate) fn query(reference: &str) -> Result<[&str; 5]> {
    ensure!(valid_ref_name(reference), "invalid literal Git reference");
    Ok(["for-each-ref", "--count=1", FORMAT, "--", reference])
}

pub(crate) fn pair<'a>(first: &'a str, second: &'a str) -> [&'a str; 6] {
    ["for-each-ref", "--count=2", FORMAT, "--", first, second]
}

pub(crate) fn commit_pair(bytes: &[u8], first: &str, second: &str) -> Result<Option<[String; 2]>> {
    let a = ExactRef::parse(bytes, first, true)?.direct();
    let b = ExactRef::parse(bytes, second, true)?.direct();
    Ok(a.zip(b).map(|(a, b)| [a, b]))
}

#[derive(PartialEq, Eq)]
pub(crate) enum ExactRef {
    Object(String),
    Missing,
    Symbolic,
}

impl ExactRef {
    pub(crate) fn parse(bytes: &[u8], reference: &str, commit_only: bool) -> Result<Self> {
        for line in bytes.split(|byte| *byte == b'\n') {
            let mut fields = line.split(|byte| *byte == 0);
            if fields.next() != Some(reference.as_bytes()) {
                continue;
            }
            let (Some(kind), Some(oid), Some(target), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                anyhow::bail!("invalid Git reference record");
            };
            if !target.is_empty() {
                return Ok(Self::Symbolic);
            }
            let oid = std::str::from_utf8(oid)?;
            ensure!(
                valid_object_id(oid) && !zero_oid(oid) && !kind.is_empty(),
                "invalid Git reference object"
            );
            if commit_only && kind != b"commit" {
                return Ok(Self::Missing);
            }
            return Ok(Self::Object(oid.to_owned()));
        }
        Ok(Self::Missing)
    }

    pub(crate) fn checked(output: &Output, reference: &str, len: usize) -> Result<Self> {
        ensure!(
            output.status.success() && output.stderr.is_empty(),
            "could not inspect Git reference: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let value = Self::parse(&output.stdout, reference, false)?;
        if let Self::Object(oid) = &value {
            ensure!(oid.len() == len, "unexpected reference object ID length");
        }
        Ok(value)
    }

    pub(crate) fn direct(self) -> Option<String> {
        match self {
            Self::Object(oid) => Some(oid),
            _ => None,
        }
    }
}
