use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use rcgen::{CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256};
use rustbox_api::Fingerprint;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use time::{Duration, OffsetDateTime};

/// Reads the server's key and certificate, or creates them the first time.
pub(crate) fn identity(dir: &Path) -> anyhow::Result<(Arc<ServerConfig>, Fingerprint)> {
    let file = dir.join("identity.pem");
    let pem = match fs::read(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let pem = create()?.into_bytes();
            save(&file, &pem)?;
            pem
        }
        read => read?,
    };
    let chain = CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>().context("the certificate can't be read")?;
    let fingerprint = rustbox_link::fingerprint(chain.first().context("there is no certificate")?)?;
    let key = PrivateKeyDer::from_pem_slice(&pem).context("the key can't be read")?;
    let config = ServerConfig::builder_with_provider(rustbox_link::crypto()).with_protocol_versions(&[&rustls::version::TLS13])?;
    Ok((Arc::new(config.with_no_client_auth().with_single_cert(chain, key)?), fingerprint))
}

fn create() -> anyhow::Result<String> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let now = OffsetDateTime::now_utc();
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "rust-box");
    params.not_before = now - Duration::DAY;
    params.not_after = now.replace_year(now.year() + 50).unwrap_or(now + Duration::days(50 * 365)); // it may be February 29
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    Ok(params.self_signed(&key)?.pem() + &key.serialize_pem())
}

/// Temporary file and rename: a half-written identity would lock every device out.
pub(crate) fn save(file: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = file.with_added_extension("tmp");
    let _ = fs::remove_file(&tmp); // left by a write that was cut short
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(&tmp)?;
    out.write_all(data)?;
    out.sync_all()?;
    drop(out);
    fs::rename(&tmp, file)?;
    if cfg!(unix)
        && let Some(dir) = file.parent()
    {
        File::open(dir)?.sync_all()?; // so the rename itself survives a power cut
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_created_once() {
        let dir = rustbox_testutil::dir();
        let (_, fp) = identity(&dir).unwrap();
        let pem = fs::read(dir.join("identity.pem")).unwrap();
        assert_eq!(identity(&dir).unwrap().1, fp);
        assert_eq!(fs::read(dir.join("identity.pem")).unwrap(), pem);
        assert_eq!(fs::read_dir(&*dir).unwrap().count(), 1, "a temporary file was left behind");
    }

    /// Replacing it would lock every device out.
    #[test]
    fn a_damaged_one_is_not_replaced() {
        let (dir, other) = (rustbox_testutil::dir(), rustbox_testutil::dir());
        identity(&dir).unwrap();
        identity(&other).unwrap();
        let file = dir.join("identity.pem");
        let (good, foreign) = (fs::read_to_string(&file).unwrap(), fs::read_to_string(other.join("identity.pem")).unwrap());
        let key = good.find("-----BEGIN PRIVATE").unwrap();
        let mixed = format!("{}{}", &good[..key], &foreign[foreign.find("-----BEGIN PRIVATE").unwrap()..]);
        for bad in ["", &good[..key], &good[key..], &good[..good.len() / 3], &mixed] {
            fs::write(&file, bad).unwrap();
            assert!(identity(&dir).is_err(), "{bad}");
            assert_eq!(fs::read_to_string(&file).unwrap(), bad);
        }
    }
}
