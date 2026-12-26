//! An encrypted connection to a database: rustls, and for Postgres its joint to the driver.
//!
//! The driver speaks Postgres and asks somebody else for TLS, through two traits: make a
//! connector for a host, and wrap a stream with it. This is that somebody. It is short because
//! `tokio-rustls` does the wrapping; what is here is what an operator has an opinion about —
//! which authorities are trusted, and what a refused certificate says.
//!
//! **There is no unverified mode.** libpq's `sslmode=require` encrypts and checks nothing, which
//! stops somebody reading the wire and not somebody answering in the server's place — with the
//! password as the first thing that is sent to them. Here every encrypted connection checks the
//! certificate against the trusted authorities and against the host's name, whichever mode asked
//! for it, and a certificate that fails says which file would make it pass.

use std::error::Error;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use sha2::{Digest, Sha256, Sha384, Sha512};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, InvalidDnsNameError, ServerName};
use tokio_rustls::rustls::{
    self, crypto::ring, CertificateError, ClientConfig, RootCertStore, DEFAULT_VERSIONS,
};
use tokio_rustls::TlsConnector;

/// What an encrypted connection is made with: the authorities it trusts.
#[derive(Clone, Debug)]
pub(super) struct Tls {
    config: Arc<ClientConfig>,
}

impl Tls {
    /// Trust the public authorities, and those in `ca_file` beside them.
    ///
    /// The file is read here, so at each connection: an authority that rotates its certificates
    /// — a managed Postgres's does, on a published date — is a file replaced and not a restart.
    ///
    /// `speaks` is the protocol the server is told it will hear (ALPN).
    ///
    /// # Errors
    ///
    /// A sentence naming the file, when it cannot be read or holds no certificate.
    pub(super) fn trusting(ca_file: Option<&Path>, speaks: Option<&[u8]>) -> Result<Tls, String> {
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(path) = ca_file {
            let unreadable = |why: String| format!("`ca_file` {}: {why}", path.display());
            let pem = std::fs::read(path).map_err(|e| unreadable(e.to_string()))?;
            let certificates = CertificateDer::pem_slice_iter(&pem)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| unreadable(format!("it is not PEM: {e}")))?;
            // A bundle may hold a certificate this reader cannot use beside the one that is
            // needed, so only a file that gives none is refused; what is missing is said by the
            // connection that needed it.
            let (added, _) = roots.add_parsable_certificates(certificates);
            if added == 0 {
                return Err(unreadable(
                    "it holds no certificate; it is the PEM file of the authority that signed \
                     the server's certificate, `-----BEGIN CERTIFICATE-----` and what follows"
                        .to_string(),
                ));
            }
        }
        // The provider is named rather than left to a process-wide default: two libraries in one
        // process may each expect to have set it, and one that has not been set is a panic.
        //
        // rustls deprecates ring's for having no post-quantum key exchange. The other provider
        // needs a C toolchain and cmake to build, and would be a second one in a tree where
        // `ureq` already brings this; so the day `ureq` moves is the day this does.
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(DEFAULT_VERSIONS)
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = speaks.into_iter().map(<[u8]>::to_vec).collect();
        Ok(Tls {
            config: Arc::new(config),
        })
    }

    /// `stream`, encrypted, to the host with this name.
    pub(super) async fn wrap<S>(
        &self,
        host: &str,
        stream: S,
    ) -> io::Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<S>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let host = ServerName::try_from(host.to_string()).map_err(io::Error::other)?;
        TlsConnector::from(Arc::clone(&self.config))
            .connect(host, stream)
            .await
    }
}

impl<S> MakeTlsConnect<S> for Tls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = Encrypted<S>;
    type TlsConnect = Handshake;
    type Error = InvalidDnsNameError;

    fn make_tls_connect(&mut self, host: &str) -> Result<Handshake, InvalidDnsNameError> {
        Ok(Handshake {
            connector: TlsConnector::from(Arc::clone(&self.config)),
            host: ServerName::try_from(host.to_string())?,
        })
    }
}

/// One connection's handshake, with the host it must prove to be.
pub(super) struct Handshake {
    connector: TlsConnector,
    host: ServerName<'static>,
}

impl<S> TlsConnect<S> for Handshake
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = Encrypted<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Encrypted<S>>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move { Ok(Encrypted(self.connector.connect(self.host, stream).await?)) })
    }
}

/// The encrypted stream, as the driver takes one.
pub(super) struct Encrypted<S>(tokio_rustls::client::TlsStream<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Encrypted<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Encrypted<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for Encrypted<S> {
    /// The server's certificate, hashed, for a password exchange that proves both ends saw the
    /// same one. The certificate has been verified by now, so this adds little here; it is
    /// answered because a connection string may insist on it (`channel_binding=require`, which
    /// some providers put in every string they hand out).
    fn channel_binding(&self) -> ChannelBinding {
        self.0
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .and_then(|certificate| end_point(certificate))
            .map_or_else(ChannelBinding::none, ChannelBinding::tls_server_end_point)
    }
}

/// `tls-server-end-point` for a certificate (RFC 5929 §4.1): its bytes, hashed with the hash its
/// signature uses. `None` for a signature whose hash this does not read off its algorithm's name
/// — RSA-PSS keeps it in the parameters, Ed25519 has none to give — and then the password
/// exchange goes without the binding, as every server allows.
fn end_point(certificate: &[u8]) -> Option<Vec<u8>> {
    // Certificate ::= SEQUENCE { tbsCertificate SEQUENCE, signatureAlgorithm SEQUENCE { OID … } … }
    let (fields, _) = der(certificate, SEQUENCE)?;
    let (_, after_tbs) = der(fields, SEQUENCE)?;
    let (algorithm, _) = der(after_tbs, SEQUENCE)?;
    let (oid, _) = der(algorithm, OBJECT_IDENTIFIER)?;
    // sha{256,384,512}WithRSAEncryption, 1.2.840.113549.1.1.{11,12,13}, and
    // ecdsa-with-SHA{256,384,512}, 1.2.840.10045.4.3.{2,3,4}.
    match oid {
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]
        | [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02] => {
            Some(Sha256::digest(certificate).to_vec())
        }
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c]
        | [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03] => {
            Some(Sha384::digest(certificate).to_vec())
        }
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d]
        | [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04] => {
            Some(Sha512::digest(certificate).to_vec())
        }
        _ => None,
    }
}

const SEQUENCE: u8 = 0x30;
const OBJECT_IDENTIFIER: u8 = 0x06;

/// The first DER element of `input`, which must have this tag: its contents, and what follows it.
fn der(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&found, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    if found != tag {
        return None;
    }
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let bytes = usize::from(first & 0x7f);
        if bytes == 0 || bytes > 4 || rest.len() < bytes {
            return None;
        }
        let (length, rest) = rest.split_at(bytes);
        let length = length
            .iter()
            .fold(0usize, |n, b| (n << 8) | usize::from(*b));
        (length, rest)
    };
    (rest.len() >= length).then(|| rest.split_at(length))
}

/// Why a server's certificate was refused, and whether trying again could change that.
pub(super) struct Refused {
    pub reason: String,
    /// `false` when it is the manifest or the connection string that has to change.
    pub retryable: bool,
}

/// What a failed connection says when it failed on the server's certificate; `None` when it
/// failed on anything else.
pub(super) fn refused(error: &(dyn Error + 'static), ca_file: Option<&PathBuf>) -> Option<Refused> {
    let certificate = certificate_error(error)?;
    let verified = "dagpane verifies every encrypted connection, whatever mode its connection \
                    string names, and has no mode that does not";
    let (reason, retryable) = match certificate {
        CertificateError::UnknownIssuer => (
            match ca_file {
                None => format!(
                    "the server's certificate is not signed by a public authority; a managed \
                     database's is usually signed by its provider's own, so download that \
                     authority's PEM bundle and name it in `sql` as `ca_file = \"…\"` ({verified})"
                ),
                Some(path) => format!(
                    "the server's certificate is signed by no authority in `ca_file` {} and by no \
                     public one; name the bundle of the authority that signed it ({verified})",
                    path.display()
                ),
            },
            false,
        ),
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => (
            format!(
                "the server's certificate is for another host: {certificate}; connect by a name \
                 it was issued for ({verified})"
            ),
            false,
        ),
        // Expired, not yet valid, a signature that does not check: the server's to fix, and a
        // later try finds out whether it has been.
        _ => (
            format!("the server's certificate was refused: {certificate} ({verified})"),
            true,
        ),
    };
    Some(Refused { reason, retryable })
}

/// The certificate error under a failed connection, if there is one. rustls's error arrives
/// inside an `io::Error`, whose `source` is its contents' source and never the contents.
fn certificate_error<'a>(error: &'a (dyn Error + 'static)) -> Option<&'a CertificateError> {
    let mut at = Some(error);
    while let Some(error) = at {
        let found = error.downcast_ref::<rustls::Error>().or_else(|| {
            error
                .downcast_ref::<io::Error>()?
                .get_ref()?
                .downcast_ref::<rustls::Error>()
        });
        if let Some(found) = found {
            return match found {
                rustls::Error::InvalidCertificate(certificate) => Some(certificate),
                _ => None,
            };
        }
        at = error.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use tokio_rustls::rustls::pki_types::PrivateKeyDer;
    use tokio_rustls::rustls::{ServerConfig, ServerConnection, StreamOwned};

    use super::*;
    use crate::{Source, SourceError, SqlSource};

    // An authority made for this file, and a certificate it signed for `localhost` alone, both
    // good until 2126. The authority's key was thrown away; the server's is below, and opens
    // nothing.
    const AUTHORITY: &str = "MIIBmDCCAT+gAwIBAgIUN4u941+RoIHfvp/8jiHnFLAhGiwwCgYIKoZIzj0EAwIw \
         ITEfMB0GA1UEAwwWZGFncGFuZSB0ZXN0IGF1dGhvcml0eTAgFw0yNjEyMjIwNjIw \
         MTVaGA8yMTI2MTEyODA2MjAxNVowITEfMB0GA1UEAwwWZGFncGFuZSB0ZXN0IGF1 \
         dGhvcml0eTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDcoXhS9MpC2X1xx2PX8 \
         fJpbUA7b5dpCeWfPj7YlsR8KPUVeGWHMjvkdQAk0TVlp43Etpa/m6Rxet3XWCLQO \
         A2CjUzBRMB0GA1UdDgQWBBTZPrWLrYLzXydVPi7c6ZJOBGYSDTAfBgNVHSMEGDAW \
         gBTZPrWLrYLzXydVPi7c6ZJOBGYSDTAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49 \
         BAMCA0cAMEQCIDiAOR1IM5BJvoI46UuMT5lSc+HlzpONlEiqSTAflxetAiBKzpNS \
         eKkXdLl0e5+OQkaLg7vL33p7mxXmaubPvceJBA==";
    const SERVER: &str = "MIIBsDCCAVegAwIBAgIUfSBoNvB3oDCzrFsFzY+vZK4gPmMwCgYIKoZIzj0EAwIw \
         ITEfMB0GA1UEAwwWZGFncGFuZSB0ZXN0IGF1dGhvcml0eTAgFw0yNjEyMjIwNjIw \
         MTVaGA8yMTI2MTEyODA2MjAxNVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYH \
         KoZIzj0CAQYIKoZIzj0DAQcDQgAE9ATIwM6CHmhkBrz2E7PidjJY7NKTDa8zoo7D \
         1NYjPPYsWzYaO+Ns81chiwWHyqueCzDAVOeTPXWx/9GO7YUvP6N4MHYwFAYDVR0R \
         BA0wC4IJbG9jYWxob3N0MAkGA1UdEwQCMAAwEwYDVR0lBAwwCgYIKwYBBQUHAwEw \
         HQYDVR0OBBYEFLWRfsxTO1FJ0dxNAg7i7abmn+jJMB8GA1UdIwQYMBaAFNk+tYut \
         gvNfJ1U+Ltzpkk4EZhINMAoGCCqGSM49BAMCA0cAMEQCIEt99JkgyyTxd3dNr/EB \
         XI8PWBwLoNdCYN3HUOx2kILhAiAvKKnh//Qx8LpfoLgscp1d4rZ2BrW5S/RgEniz \
         g7/wAA==";
    const SERVER_KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg1tlxzupewwkfGAs5 \
         l9UiZbs7KmtrFrye2SMOHDUdiyKhRANCAAT0BMjAzoIeaGQGvPYTs+J2Mljs0pMN \
         rzOijsPU1iM89ixbNho742zzVyGLBYfKq54LMMBU55M9dbH/0Y7thS8/";

    /// One of the constants above as the file it was: PEM is not kept in the tree, where a
    /// scanner would be right to ask about it.
    fn pem(label: &str, body: &str) -> String {
        format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
    }

    fn certificate(body: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(pem("CERTIFICATE", body).as_bytes()).unwrap()
    }

    /// The first of a Postgres server, for one connection: it agrees to encrypt, shakes hands,
    /// and then refuses the password. What it returns is the protocol the client asked for —
    /// `None` when the handshake never finished.
    fn server() -> (u16, JoinHandle<Option<Vec<u8>>>) {
        let key = PrivateKeyDer::from_pem_slice(pem("PRIVATE KEY", SERVER_KEY).as_bytes()).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(DEFAULT_VERSIONS)
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate(SERVER)], key)
            .unwrap();
        config.alpn_protocols = vec![b"postgresql".to_vec()];

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 8];
            socket.read_exact(&mut request).unwrap();
            assert_eq!(request, [0, 0, 0, 8, 4, 210, 22, 47], "SSLRequest");
            socket.write_all(b"S").unwrap();

            let session = ServerConnection::new(Arc::new(config)).unwrap();
            let mut stream = StreamOwned::new(session, socket);
            let mut length = [0; 4];
            stream.read_exact(&mut length).ok()?;
            let mut startup = vec![0; u32::from_be_bytes(length) as usize - 4];
            stream.read_exact(&mut startup).ok()?;
            let fields = b"SFATAL\0VFATAL\0C28P01\0Mpassword authentication failed\0\0";
            let mut refusal = vec![b'E'];
            refusal.extend((fields.len() as u32 + 4).to_be_bytes());
            refusal.extend(fields);
            stream.write_all(&refusal).ok()?;
            stream.conn.alpn_protocol().map(<[u8]>::to_vec)
        });
        (port, served)
    }

    fn source(host: &str, port: u16, mode: &str) -> SqlSource {
        SqlSource::new(
            format!("postgres://app:hunter2@{host}:{port}/sales?sslmode={mode}"),
            "select 1 as n",
        )
        .unwrap()
    }

    #[test]
    fn a_named_authority_is_trusted_and_the_connection_is_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, pem("CERTIFICATE", AUTHORITY)).unwrap();

        for mode in ["require", "verify-ca", "verify-full"] {
            let (port, served) = server();
            let refused = source("localhost", port, mode)
                .with_ca_file(&ca)
                .unwrap()
                .schema()
                .unwrap_err();
            // Refused by the server, over the encrypted connection: the handshake is done.
            assert!(
                refused
                    .to_string()
                    .contains("password authentication failed"),
                "{mode}: {refused}"
            );
            assert_eq!(served.join().unwrap().as_deref(), Some(&b"postgresql"[..]));
        }
    }

    #[test]
    fn no_mode_accepts_a_certificate_nobody_vouched_for() {
        // `require` with the rest: libpq would connect here, and hand over the password.
        for mode in ["require", "verify-ca", "verify-full"] {
            let (port, served) = server();
            let refused = source("localhost", port, mode).schema().unwrap_err();
            assert!(
                matches!(refused, SourceError::Misconfigured { .. }),
                "{mode}: {refused:?}"
            );
            let said = refused.to_string();
            assert!(said.contains("`ca_file = \"…\"`"), "{mode}: {said}");
            assert!(said.contains("has no mode that does not"), "{mode}: {said}");
            assert!(!said.contains("hunter2"), "{mode}: {said}");
            assert_eq!(served.join().unwrap(), None, "{mode}: nothing was sent");
        }
    }

    #[test]
    fn a_certificate_for_another_host_is_refused_whatever_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, pem("CERTIFICATE", AUTHORITY)).unwrap();

        // `verify-ca` is the one that would not mind, in libpq.
        for mode in ["require", "verify-ca", "verify-full"] {
            let (port, served) = server();
            let refused = source("127.0.0.1", port, mode)
                .with_ca_file(&ca)
                .unwrap()
                .schema()
                .unwrap_err();
            assert!(
                matches!(refused, SourceError::Misconfigured { .. }),
                "{mode}: {refused:?}"
            );
            let said = refused.to_string();
            assert!(said.contains("another host"), "{mode}: {said}");
            assert!(said.contains("localhost"), "names what it is for: {said}");
            assert_eq!(served.join().unwrap(), None, "{mode}: nothing was sent");
        }
    }

    #[test]
    fn a_server_that_will_not_encrypt_is_refused_rather_than_spoken_to_in_the_clear() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 8];
            socket.read_exact(&mut request).unwrap();
            socket.write_all(b"N").unwrap();
            let mut rest = Vec::new();
            let _ = socket.read_to_end(&mut rest);
            rest
        });
        let refused = source("localhost", port, "require").schema().unwrap_err();
        assert!(refused.to_string().contains("TLS"), "{refused}");
        assert_eq!(served.join().unwrap(), b"", "nothing was sent in the clear");
    }

    #[test]
    fn the_end_point_is_the_certificate_hashed_as_its_signature_was() {
        // The hash is `sha256sum` over the same bytes, not this function's own answer.
        let hash = end_point(&certificate(SERVER)).unwrap();
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "21f1b8d2a11d1bcc984dbc6d7df68cd14c1c3049f6282e735d99b21dc619f986"
        );

        // The walk and the table alone: an empty body, then an algorithm.
        let signed_by = |oid: &[u8]| {
            let mut algorithm = vec![OBJECT_IDENTIFIER, oid.len() as u8];
            algorithm.extend(oid);
            let mut fields = vec![SEQUENCE, 0, SEQUENCE, algorithm.len() as u8];
            fields.extend(algorithm);
            let mut certificate = vec![SEQUENCE, 0x81, fields.len() as u8];
            certificate.extend(fields);
            end_point(&certificate).map(|hash| hash.len())
        };
        let rsa = |last| [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, last];
        let ecdsa = |last| [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, last];
        assert_eq!(signed_by(&rsa(0x0b)), Some(32));
        assert_eq!(signed_by(&rsa(0x0c)), Some(48));
        assert_eq!(signed_by(&rsa(0x0d)), Some(64));
        assert_eq!(signed_by(&ecdsa(2)), Some(32));
        assert_eq!(signed_by(&ecdsa(3)), Some(48));
        assert_eq!(signed_by(&ecdsa(4)), Some(64));
        assert_eq!(signed_by(&rsa(0x0a)), None, "RSA-PSS");
        assert_eq!(signed_by(&[0x2b, 0x65, 0x70]), None, "Ed25519");
    }

    #[test]
    fn a_certificate_cut_short_has_no_end_point_and_is_no_panic() {
        let whole = certificate(SERVER);
        for length in 0..whole.len() {
            assert_eq!(end_point(&whole[..length]), None, "{length} bytes");
        }
        assert_eq!(
            end_point(&[SEQUENCE, 0x84, 0xff, 0xff, 0xff, 0xff, 0]),
            None
        );
        assert_eq!(
            end_point(&[SEQUENCE, 0x80, 0, 0]),
            None,
            "indefinite length"
        );
    }

    #[test]
    fn a_ca_file_that_gives_no_authority_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("rds-ca.pem");
        let said = Tls::trusting(Some(&missing), None).unwrap_err();
        assert!(
            said.contains("`ca_file`") && said.contains("rds-ca.pem"),
            "{said}"
        );

        for (name, holds) in [
            ("empty", String::new()),
            ("prose", "the certificate is attached".to_string()),
            (
                "not-a-certificate",
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_string(),
            ),
            (
                "cut-short",
                "-----BEGIN CERTIFICATE-----\nAAAA\n".to_string(),
            ),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, holds).unwrap();
            let said = Tls::trusting(Some(&path), None).unwrap_err();
            assert!(said.contains("`ca_file`") && said.contains(name), "{said}");
        }
        assert!(
            Tls::trusting(None, None).is_ok(),
            "the public authorities alone"
        );
    }
}
