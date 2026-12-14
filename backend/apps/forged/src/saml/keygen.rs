use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use clap::Args;
use jiff::{SignedDuration, Timestamp};

const OPENSSL_CONFIG: &str = "\
[req]
distinguished_name = forge_subject

[ca]
default_ca = forge_ca

[forge_ca]
database = index.txt
new_certs_dir = .
serial = serial
default_md = sha256
policy = forge_policy
x509_extensions = forge_sp

[forge_subject]
organizationName = forged

[forge_policy]
organizationName = supplied
commonName = optional

[forge_sp]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = clientAuth, serverAuth
";

#[derive(Args)]
pub(crate) struct Options {
    /// Directory in which to write saml.crt and saml.key.
    #[arg(long, default_value = ".")]
    out: PathBuf,
    /// Certificate subject common name.
    #[arg(long, default_value = "forged-sp")]
    cn: String,
    /// Certificate validity in years.
    #[arg(long, default_value_t = 5)]
    years: u32,
}

pub(crate) fn run(options: Options) -> Result<()> {
    let now = Timestamp::now();
    let expiration = expiration(now, options.years)?;
    ensure!(
        !options.cn.chars().any(char::is_control),
        "--cn contains a control character"
    );
    let subject = if options.cn.is_empty() {
        "/O=forged".to_owned()
    } else {
        format!(
            "/O=forged/CN={}",
            options
                .cn
                .replace('\\', "\\\\")
                .replace('/', "\\/")
                .replace('+', "\\+")
        )
    };
    fs::create_dir_all(&options.out).context("create SAML output directory")?;
    let stage = tempfile::Builder::new()
        .prefix(".saml-keygen-")
        .tempdir_in(&options.out)?;
    let work = stage.path();
    fs::write(work.join("openssl.cnf"), OPENSSL_CONFIG)?;
    fs::write(work.join("index.txt"), b"")?;
    let serial =
        i64::try_from(now.as_nanosecond()).context("certificate serial timestamp out of range")?;
    fs::write(work.join("serial"), format!("{serial:016X}\n"))?;

    openssl(
        work,
        "generate RSA key and certificate request",
        &[
            "req",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-utf8",
            "-batch",
            "-sha256",
            "-config",
            "openssl.cnf",
            "-subj",
            &subject,
            "-keyout",
            "saml.key",
            "-out",
            "saml.csr",
        ],
    )?;
    let key = work.join("saml.key");
    set_key_permissions(&key)?;
    openssl(
        work,
        "create self-signed SAML certificate",
        &[
            "ca",
            "-batch",
            "-selfsign",
            "-config",
            "openssl.cnf",
            "-keyfile",
            "saml.key",
            "-startdate",
            &asn1_time(now - SignedDuration::from_hours(1)),
            "-enddate",
            &asn1_time(expiration),
            "-in",
            "saml.csr",
            "-out",
            "saml.crt",
            "-notext",
        ],
    )?;

    const PKCS1_HEADER: &[u8; 31] = b"-----BEGIN RSA PRIVATE KEY-----";
    let mut header = [0; PKCS1_HEADER.len()];
    File::open(&key)?.read_exact(&mut header)?;
    if &header != PKCS1_HEADER {
        openssl(
            work,
            "encode RSA private key as PKCS#1",
            &[
                "rsa",
                "-in",
                "saml.key",
                "-traditional",
                "-out",
                "traditional.key",
            ],
        )?;
        let traditional = work.join("traditional.key");
        set_key_permissions(&traditional)?;
        fs::rename(traditional, &key)?;
    }

    let cert_path = options.out.join("saml.crt");
    let key_path = options.out.join("saml.key");
    install_pair(work, &options.out, &cert_path, &key_path)?;
    println!(
        "✓ wrote {}\n✓ wrote {}",
        cert_path.display(),
        key_path.display()
    );
    println!("\nNext: configure your SAML provider:");
    println!("  FORGED_SAML_PROVIDERS=okta");
    println!("  FORGED_SAML_OKTA_DISPLAY=\"Okta SSO\"");
    println!("  FORGED_SAML_OKTA_METADATA_URL=https://your-org.okta.com/.../sso/saml/metadata");
    println!("  FORGED_SAML_OKTA_CERT_PATH={}", cert_path.display());
    println!("  FORGED_SAML_OKTA_KEY_PATH={}", key_path.display());
    println!(
        "\nThen import SP metadata into your IdP:\n  https://<your-forge>/api/auth/saml/okta/metadata"
    );
    Ok(())
}

fn expiration(now: Timestamp, years: u32) -> Result<Timestamp> {
    ensure!(years > 0, "--years must be positive");
    let date = jiff::tz::Offset::UTC.to_datetime(now);
    let year = i16::try_from(years)
        .ok()
        .and_then(|years| date.year().checked_add(years))
        .filter(|year| *year <= 9999)
        .context("certificate expiration year out of range")?;
    let anniversary = date
        .with()
        .year(year)
        .build()
        .or_else(|_| date.with().year(year).month(3).day(1).build())?;
    Ok(jiff::tz::Offset::UTC.to_timestamp(anniversary)?)
}

fn asn1_time(time: Timestamp) -> String {
    let format = if (1950..2050).contains(&jiff::tz::Offset::UTC.to_datetime(time).year()) {
        "%y%m%d%H%M%SZ"
    } else {
        "%Y%m%d%H%M%SZ"
    };
    time.strftime(format).to_string()
}

fn openssl(directory: &Path, action: &str, args: &[&str]) -> Result<()> {
    let output = Command::new("openssl")
        .current_dir(directory)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("{action}: run openssl from PATH"))?;
    ensure!(
        output.status.success(),
        "{action}: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn set_key_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .context("restrict SAML private key permissions")?;
    }
    Ok(())
}

fn install_pair(work: &Path, out: &Path, certificate: &Path, private_key: &Path) -> Result<()> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(out.join(".saml-keygen.lock"))?;
    lock.lock().context("lock SAML output directory")?;
    let previous_certificate = work.join("previous.crt");
    let had_certificate = match fs::hard_link(certificate, &previous_certificate) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("preserve existing SAML certificate"),
    };
    fs::rename(work.join("saml.crt"), certificate).context("install SAML certificate")?;
    if let Err(error) = fs::rename(work.join("saml.key"), private_key) {
        let restore = if had_certificate {
            fs::rename(previous_certificate, certificate)
        } else {
            fs::remove_file(certificate)
        };
        if let Err(restore_error) = restore {
            return Err(error).context(format!(
                "install SAML private key and roll back certificate: {restore_error}"
            ));
        }
        return Err(error).context("install SAML private key");
    }
    Ok(())
}

#[test]
fn leap_day_expiration_and_asn1_century_boundary() -> Result<()> {
    let at: Timestamp = "2048-02-29T12:34:56Z".parse()?;
    assert_eq!(asn1_time(expiration(at, 1)?), "490301123456Z");
    assert_eq!(asn1_time(expiration(at, 2)?), "20500301123456Z");
    assert_eq!(asn1_time(expiration(at, 4)?), "20520229123456Z");
    assert!(expiration(at, u32::MAX).is_err());
    Ok(())
}
