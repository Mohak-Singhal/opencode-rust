//! Certificate store and custom server-certificate verifier (webpki plus
//! BoringSSL self-signed acceptance; extracted from `http.rs`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use super::{Source, Trust};

#[derive(Default)]
pub(super) struct Certs {
    /// The bundled roots.
    pub(super) anchors: Vec<rustls::pki_types::TrustAnchor<'static>>,
    /// Certificates read from files, without duplicates.
    pub(super) extra: Vec<CertificateDer<'static>>,
    pub(super) seen: HashSet<Vec<u8>>,
    /// Files already read (device, inode).
    pub(super) files: HashSet<(u64, u64)>,
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

impl Certs {
    /// Adds every PEM certificate in `bytes` (up to the first malformed one); returns how many were found.
    pub(super) fn add_pem(&mut self, bytes: &[u8]) -> usize {
        let mut found = 0;
        for cert in CertificateDer::pem_slice_iter(bytes).map_while(Result::ok) {
            found += 1;
            if self.seen.insert(cert.as_ref().to_vec()) {
                self.extra.push(cert);
            }
        }
        found
    }

    pub(super) fn add_dir(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            // Follows symlinks, as the hash links in /etc/ssl/certs are; each target file is read once.
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_file()
                && file_id(&meta).is_none_or(|id| self.files.insert(id))
                && let Ok(bytes) = std::fs::read(&path)
            {
                self.add_pem(&bytes);
            }
        }
    }
}

/// The OS error text without Rust's ` (os error N)` suffix, as Bun prints it.
pub(super) fn io_reason(error: &std::io::Error) -> String {
    // BoringSSL reports the C runtime's `strerror` text, which on Windows is not the system's own message (opening
    // a directory fails there with EACCES).
    if cfg!(windows) {
        match error.kind() {
            std::io::ErrorKind::NotFound => return "No such file or directory".into(),
            std::io::ErrorKind::PermissionDenied => return "Permission denied".into(),
            _ => {}
        }
    }
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// Whether the certificate's issuer name equals its subject name (DER walk of the TBSCertificate).
pub(super) fn is_self_issued(der: &[u8]) -> bool {
    /// One DER element: (tag, content, rest).
    fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, rest) = input.split_first()?;
        let (&first, mut rest) = rest.split_first()?;
        let len = if first < 0x80 {
            first as usize
        } else {
            let n = (first & 0x7f) as usize;
            if n == 0 || n > 4 || rest.len() < n {
                return None;
            }
            let len = rest[..n]
                .iter()
                .fold(0usize, |acc, &b| (acc << 8) | b as usize);
            rest = &rest[n..];
            len
        };
        (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
    }
    let names = || {
        let (_, certificate, _) = element(der)?;
        let (_, tbs, _) = element(certificate)?;
        let (tag, _, mut rest) = element(tbs)?;
        if tag == 0xa0 {
            rest = element(rest)?.2; // version, then the serial number
        }
        let rest = element(rest)?.2; // signature algorithm
        let (_, issuer, rest) = element(rest)?;
        let rest = element(rest)?.2; // validity
        let (_, subject, _) = element(rest)?;
        Some(issuer == subject)
    };
    names().unwrap_or(false)
}

/// webpki verification, plus BoringSSL's acceptance of a trusted self-signed certificate that is marked as a CA;
/// nothing is checked but the handshake signatures when `NODE_TLS_REJECT_UNAUTHORIZED=0`.
#[derive(Debug)]
pub(super) struct Verifier {
    pub(super) source: Source,
    pub(super) provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let trust = match &self.source {
            Source::Global => Trust::global(),
            Source::Owned(trust) => trust,
        };
        trust.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
