use std::{env, ffi::OsString};

// The Go CLI accepted both -name and --name. Preserve the documented
// spellings without prefix-matching flags or changing arguments after --.
const LEGACY_OPTIONS: &[&[u8]] = &[
    b"action",
    b"admin",
    b"binary",
    b"cn",
    b"config-only",
    b"data-dir",
    b"email",
    b"encrypt",
    b"force",
    b"http",
    b"metrics-addr",
    b"out",
    b"passphrase-file",
    b"pg-dump",
    b"sftp-host-key-file",
    b"sftp-key",
    b"since",
    b"ssh",
    b"to",
    b"user",
    b"years",
    b"yes",
];

pub(crate) fn args() -> Vec<OsString> {
    let mut args: Vec<_> = env::args_os().collect();
    for arg in args.iter_mut().skip(1) {
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        let Some(option) = bytes.strip_prefix(b"-") else {
            continue;
        };
        let name = option.split(|byte| *byte == b'=').next();
        if name.is_some_and(|name| LEGACY_OPTIONS.contains(&name)) {
            let mut long = OsString::from("-");
            long.push(&*arg);
            *arg = long;
        }
    }
    args
}
