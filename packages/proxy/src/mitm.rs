use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::serve::Listener;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use crate::config::default_state_path;

const CA_CERT_FILE: &str = "ca.pem";
const CA_KEY_FILE: &str = "ca-key.pem";

pub fn default_ca_dir() -> PathBuf {
    default_state_path().with_file_name("ca")
}

pub fn ca_cert_path() -> PathBuf {
    default_ca_dir().join(CA_CERT_FILE)
}

fn ca_issuer_params() -> Result<CertificateParams, String> {
    let mut params = CertificateParams::new(Vec::new()).map_err(|error| error.to_string())?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::OrganizationName, "commandcode-fleet");
    params
        .distinguished_name
        .push(DnType::CommonName, "commandcode-fleet Local CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    Ok(params)
}

fn write_private(path: &Path, content: &str) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    file.write_all(content.as_bytes())
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn ensure_ca_in(dir: &Path) -> Result<(KeyPair, rcgen::Certificate), String> {
    fs::create_dir_all(dir).map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    let cert_path = dir.join(CA_CERT_FILE);
    let key_path = dir.join(CA_KEY_FILE);
    if cert_path.exists() && key_path.exists() {
        let key_pem =
            fs::read_to_string(&key_path).map_err(|error| format!("failed to read {}: {error}", key_path.display()))?;
        let key = KeyPair::from_pem(&key_pem).map_err(|error| format!("invalid CA key: {error}"))?;
        let issuer = ca_issuer_params()?
            .self_signed(&key)
            .map_err(|error| error.to_string())?;
        return Ok((key, issuer));
    }
    let key = KeyPair::generate().map_err(|error| error.to_string())?;
    let cert = ca_issuer_params()?
        .self_signed(&key)
        .map_err(|error| error.to_string())?;
    fs::write(&cert_path, cert.pem()).map_err(|error| format!("failed to write {}: {error}", cert_path.display()))?;
    write_private(&key_path, &key.serialize_pem())?;
    Ok((key, cert))
}

fn leaf_certificate(ca_key: &KeyPair) -> Result<(rcgen::Certificate, KeyPair), String> {
    let mut params = CertificateParams::new(vec![
        "api.commandcode.ai".to_string(),
        "commandcode.ai".to_string(),
        "*.commandcode.ai".to_string(),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
    ])
    .map_err(|error| error.to_string())?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::OrganizationName, "commandcode-fleet");
    params.distinguished_name.push(DnType::CommonName, "api.commandcode.ai");
    params.is_ca = IsCa::NoCa;
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    let issuer = rcgen::Issuer::new(ca_issuer_params()?, ca_key);
    let key = KeyPair::generate().map_err(|error| error.to_string())?;
    let cert = params.signed_by(&key, &issuer).map_err(|error| error.to_string())?;
    Ok((cert, key))
}

#[allow(deprecated)]
fn acceptor_in(dir: &Path) -> Result<(TlsAcceptor, PathBuf), String> {
    let (ca_key, _issuer_cert) = ensure_ca_in(dir)?;
    let (leaf_cert, leaf_key) = leaf_certificate(&ca_key)?;
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("failed to configure TLS versions: {error}"))?
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert.der().clone()], private_key)
        .map_err(|error| format!("failed to configure TLS: {error}"))?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(Arc::new(config)), dir.join(CA_CERT_FILE)))
}

/// Ensure the local CA exists and return its certificate path.
pub fn ensure_ca() -> Result<PathBuf, String> {
    let dir = default_ca_dir();
    ensure_ca_in(&dir)?;
    Ok(dir.join(CA_CERT_FILE))
}

/// Build a TLS acceptor using the local CA and a leaf certificate for Command Code hosts.
pub fn acceptor_default() -> Result<(TlsAcceptor, PathBuf), String> {
    acceptor_in(&default_ca_dir())
}

pub struct TlsListener {
    inner: TcpListener,
    acceptor: TlsAcceptor,
}

impl TlsListener {
    pub fn new(inner: TcpListener, acceptor: TlsAcceptor) -> Self {
        Self { inner, acceptor }
    }
}

impl Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => match self.acceptor.accept(stream).await {
                    Ok(tls) => return (tls, addr),
                    Err(error) => eprintln!("[mitm] TLS handshake failed from {addr}: {error}"),
                },
                Err(error) => {
                    eprintln!("[mitm] accept failed: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    #[tokio::test]
    async fn creates_persistent_ca_and_serves_tls() {
        let dir = tempfile::tempdir().unwrap();
        let ca_dir = dir.path().join("ca");
        let (acceptor, ca_path) = acceptor_in(&ca_dir).unwrap();
        assert!(ca_path.exists());
        assert_eq!(ca_path.file_name().unwrap(), CA_CERT_FILE);
        let pem = fs::read_to_string(&ca_path).unwrap();
        assert!(pem.contains("BEGIN CERTIFICATE"));
        let (acceptor_reloaded, ca_path_again) = acceptor_in(&ca_dir).unwrap();
        assert_eq!(ca_path, ca_path_again);
        assert_eq!(fs::read_to_string(&ca_path_again).unwrap(), pem);
        drop(acceptor);

        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let listener = TlsListener::new(tcp, acceptor_reloaded);
        let app = Router::new().route("/ping", get(|| async { "pong" }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let cert = reqwest::Certificate::from_pem(pem.as_bytes()).unwrap();
        let client = reqwest::Client::builder().add_root_certificate(cert).build().unwrap();
        let response = client
            .get(format!("https://localhost:{}/ping", addr.port()))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        assert_eq!(response.text().await.unwrap(), "pong");
        server.abort();
    }
}
