pub(super) fn detect_license(bytes: &[u8]) -> &'static str {
    let lower = String::from_utf8_lossy(bytes).to_lowercase();
    let body = lower.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    LICENSES
        .iter()
        .find(|(_, phrases)| phrases.iter().all(|phrase| body.contains(phrase)))
        .map_or("", |(id, _)| id)
}

// More specific license rules come before less specific matches.
const LICENSES: &[(&str, &[&str])] = &[
    (
        "Apache-2.0",
        &[
            "apache license",
            "version 2.0",
            "licensed under the apache license",
        ],
    ),
    (
        "MIT",
        &[
            "permission is hereby granted, free of charge",
            "without restriction",
            "merchantability, fitness for a particular purpose",
        ],
    ),
    (
        "BSD-3-Clause",
        &[
            "redistribution and use in source and binary forms",
            "neither the name of",
            "contributors may be used to endorse",
        ],
    ),
    (
        "BSD-2-Clause",
        &[
            "redistribution and use in source and binary forms",
            "redistributions in binary form must reproduce",
        ],
    ),
    (
        "AGPL-3.0",
        &["gnu affero general public license", "version 3"],
    ),
    ("GPL-3.0", &["gnu general public license", "version 3"]),
    ("GPL-2.0", &["gnu general public license", "version 2"]),
    (
        "LGPL-3.0",
        &["gnu lesser general public license", "version 3"],
    ),
    (
        "LGPL-2.1",
        &["gnu lesser general public license", "version 2.1"],
    ),
    ("MPL-2.0", &["mozilla public license", "version 2.0"]),
    (
        "ISC",
        &["permission to use, copy, modify, and/or distribute this software"],
    ),
    (
        "Unlicense",
        &["this is free and unencumbered software released into the public domain"],
    ),
    ("CC0-1.0", &["creative commons cc0", "no rights reserved"]),
    ("CC-BY-4.0", &["attribution 4.0 international"]),
    ("EPL-2.0", &["eclipse public license", "version 2.0"]),
];

#[cfg(test)]
mod tests {
    use super::detect_license;

    #[test]
    fn keeps_identifiers_used_by_the_legacy_repository_index() {
        for (id, body) in [
            (
                "MIT",
                "Permission is hereby granted, free of charge, to use the software without restriction.\nMERCHANTABILITY,\nFITNESS FOR A PARTICULAR PURPOSE",
            ),
            (
                "Apache-2.0",
                "Apache License\nVersion 2.0, January 2004\nLicensed under the Apache License, Version 2.0",
            ),
            (
                "BSD-3-Clause",
                "Redistribution and use in source and binary forms.\nRedistributions in binary form must reproduce the notice.\nNeither the name of the holder nor its contributors may be used to endorse products.",
            ),
            ("AGPL-3.0", "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3"),
            (
                "ISC",
                "Permission to use, copy, modify, and/or distribute this software",
            ),
            (
                "Unlicense",
                "This is free and unencumbered software released into the public domain.",
            ),
            ("", "this is just some text"),
            ("", ""),
        ] {
            assert_eq!(detect_license(body.as_bytes()), id, "input {body:?}");
        }
    }
}
