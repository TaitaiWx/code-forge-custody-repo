use std::sync::LazyLock;

use regex::Regex;

use crate::client::Values;

static USES_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)@([A-Za-z0-9_.-]+)$").unwrap()
});

enum Builtin {
    Cache,
    Checkout,
    SetupNode,
    SetupGo,
    SetupPython,
    SetupJava,
    UploadArtifact,
    DownloadArtifact,
}

impl Builtin {
    fn parse(reference: &str) -> Option<Self> {
        let action = USES_REF.captures(reference)?;
        if &action[1] != "actions" {
            return None;
        }
        match &action[2] {
            "cache" => Some(Self::Cache),
            "checkout" => Some(Self::Checkout),
            "setup-node" => Some(Self::SetupNode),
            "setup-go" => Some(Self::SetupGo),
            "setup-python" => Some(Self::SetupPython),
            "setup-java" => Some(Self::SetupJava),
            "upload-artifact" => Some(Self::UploadArtifact),
            "download-artifact" => Some(Self::DownloadArtifact),
            _ => None,
        }
    }
}

pub fn is_builtin_action(uses: &str) -> bool {
    Builtin::parse(uses).is_some()
}

pub fn is_cache(uses: &str) -> bool {
    uses.starts_with("actions/cache@") && matches!(Builtin::parse(uses), Some(Builtin::Cache))
}

pub fn uses_workspace(step: &crate::workflow::Step) -> bool {
    step.uses.starts_with("actions/checkout@")
        && step.with.is_empty()
        && step.working_directory.is_empty()
        && step.env.is_empty()
        && step.shell.is_empty()
        && matches!(Builtin::parse(&step.uses), Some(Builtin::Checkout))
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn path_escape(value: &str) -> String {
    let mut escaped = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~:@&=+$".contains(&byte) {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

pub fn translate(uses: &str, with: &Values) -> Option<String> {
    let action = Builtin::parse(uses)?;
    let input = |key, default| {
        with.get(key)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(default)
    };
    Some(match action {
        Builtin::Checkout => {
            let path = input("path", "");
            if path.is_empty() {
                "echo 'forged: actions/checkout is a no-op (source already checked out)'\n"
                    .to_owned()
            } else {
                let path = shell_quote(path);
                format!("mkdir -p -- {path} && cp -a -- . {path}\n")
            }
        }
        Builtin::SetupNode => {
            let version = shell_quote(input("node-version", "lts"));
            r##"set -euo pipefail
NV=__VERSION__
case "$NV" in lts) NV=20 ;; latest) NV=22 ;; esac
echo "forged: installing Node $NV"
curl -fsSL "https://nodejs.org/dist/latest-v${NV%%.*}.x/" >/tmp/idx
TAR=$(grep -oE "node-v${NV%%.*}[^\"]*linux-x64.tar.xz" /tmp/idx | head -1)
curl -fsSL "https://nodejs.org/dist/latest-v${NV%%.*}.x/${TAR}" -o /tmp/node.tar.xz
tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1
node --version
"##
            .replacen("__VERSION__", &version, 1)
        }
        Builtin::SetupGo => {
            let version = shell_quote(input("go-version", "1.22"));
            r##"set -euo pipefail
GV=__VERSION__
ARCH=$(uname -m); case "$ARCH" in x86_64) ARCH=amd64;; aarch64|arm64) ARCH=arm64;; esac
TAR="go${GV}.linux-${ARCH}.tar.gz"
echo "forged: installing $TAR"
curl -fsSL "https://go.dev/dl/${TAR}" -o /tmp/go.tar.gz
rm -rf /usr/local/go && tar -xzf /tmp/go.tar.gz -C /usr/local
ln -sf /usr/local/go/bin/go /usr/local/bin/go
go version
"##
            .replacen("__VERSION__", &version, 1)
        }
        Builtin::SetupPython => {
            let version = shell_quote(input("python-version", "3.12"));
            r##"set -euo pipefail
PV=__VERSION__
echo "forged: installing Python $PV (best-effort via apt)"
if command -v apt-get >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq "python${PV%%.*}" "python${PV%%.*}-venv" || apt-get install -y -qq python3 python3-venv
fi
python3 --version
"##
                .replacen("__VERSION__", &version, 1)
        }
        Builtin::SetupJava => {
            let version = shell_quote(input("java-version", "17"));
            r##"set -euo pipefail
JV=__VERSION__
echo "forged: installing JDK $JV"
if command -v apt-get >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq "openjdk-${JV}-jdk-headless" || apt-get install -y -qq default-jdk-headless
fi
java -version
"##
            .replacen("__VERSION__", &version, 1)
        }
        Builtin::UploadArtifact => {
            let name = shell_quote(&path_escape(input("name", "artifact")));
            let path = shell_quote(input("path", "."));
            r##"set -eu
NAME=__NAME__
ARTIFACT_PATH=__PATH__
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' 0
if [ -d "$ARTIFACT_PATH" ]; then
  tar -C "$ARTIFACT_PATH" -czf "$TMP/artifact.tgz" .
else
  tar -C "$(dirname "$ARTIFACT_PATH")" -czf "$TMP/artifact.tgz" "./$(basename "$ARTIFACT_PATH")"
fi
curl -sSf -X PUT --data-binary @"$TMP/artifact.tgz" \
  -H "Authorization: Bearer ${FORGED_JOB_TOKEN:-}" \
  "${FORGED_API_URL:-http://localhost:8080}/api/ci/artifacts/${NAME}"
echo "forged: uploaded artifact ${NAME}"
"##
            .replacen("__PATH__", &path, 1)
            .replacen("__NAME__", &name, 1)
        }
        Builtin::DownloadArtifact => {
            if input("name", "").is_empty() {
                return Some("echo 'download-artifact: missing name input' >&2; exit 1\n".into());
            }
            let name = shell_quote(&path_escape(input("name", "")));
            let path = shell_quote(input("path", "."));
            r##"set -eu
NAME=__NAME__
DEST=__PATH__
TMP=$(mktemp)
trap 'rm -f "$TMP"' 0
mkdir -p "$DEST"
curl -sSf -o "$TMP" \
  -H "Authorization: Bearer ${FORGED_JOB_TOKEN:-}" \
  "${FORGED_API_URL:-http://localhost:8080}/api/ci/artifacts/download/by-name/${NAME}"
tar -xzf "$TMP" -C "$DEST"
echo "forged: downloaded artifact ${NAME} → $DEST"
"##
            .replacen("__PATH__", &path, 1)
            .replacen("__NAME__", &name, 1)
        }
        Builtin::Cache => return None,
    })
}
