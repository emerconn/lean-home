//! Minimal async HTTP/1.1 + HTTPS client on hyper and rustls (no extra crates beyond the lockfile).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use http::{HeaderName, HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme,
};
use serde_json::{Map, Value};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub basic_auth: Option<(String, String)>,
    pub verify_ssl: bool,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Map<String, Value>,
    pub body: String,
}

/// Execute an HTTP/1.1 request with optional TLS and timeout.
pub async fn send(req: HttpRequest) -> Result<HttpResponse, String> {
    tokio::time::timeout(req.timeout, send_inner(req))
        .await
        .map_err(|_| "HTTP request timed out".to_string())?
}

async fn send_inner(req: HttpRequest) -> Result<HttpResponse, String> {
    let uri: Uri = req
        .url
        .parse()
        .map_err(|e| format!("invalid URL {:?}: {e}", req.url))?;
    let scheme = uri.scheme_str().unwrap_or("http");
    let tls = match scheme {
        "http" => false,
        "https" => true,
        other => return Err(format!("unsupported URL scheme {other:?}")),
    };
    let host = uri
        .host()
        .ok_or_else(|| format!("URL missing host: {:?}", req.url))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let addr = format!("{host}:{port}");
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();

    let method: Method = req
        .method
        .to_ascii_uppercase()
        .parse()
        .map_err(|e| format!("invalid HTTP method {:?}: {e}", req.method))?;

    let mut builder = Request::builder().method(method).uri(path_and_query);
    let mut has_host = false;
    let mut has_auth = false;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        if k.eq_ignore_ascii_case("authorization") {
            has_auth = true;
        }
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| format!("invalid header name {k:?}: {e}"))?;
        let val =
            HeaderValue::from_str(v).map_err(|e| format!("invalid header value for {k:?}: {e}"))?;
        builder = builder.header(name, val);
    }
    if !has_host {
        let host_hdr = if (tls && port == 443) || (!tls && port == 80) {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        builder = builder.header(http::header::HOST, host_hdr);
    }
    if !has_auth && let Some((user, pass)) = &req.basic_auth {
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        builder = builder.header(http::header::AUTHORIZATION, format!("Basic {encoded}"));
    }
    let body_bytes = Bytes::from(req.body.unwrap_or_default());
    let request = builder
        .body(Full::new(body_bytes))
        .map_err(|e| format!("failed to build HTTP request: {e}"))?;

    let tcp = TcpStream::connect(&addr)
        .await
        .map_err(|e| format!("connect {addr}: {e}"))?;

    let resp = if tls {
        let connector = TlsConnector::from(tls_config(req.verify_ssl));
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| format!("invalid TLS server name {host:?}"))?;
        let tls_stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("TLS handshake {addr}: {e}"))?;
        drive_http1(TokioIo::new(tls_stream), request).await?
    } else {
        drive_http1(TokioIo::new(tcp), request).await?
    };

    let status = resp.status().as_u16();
    let mut headers = Map::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            headers.insert(k.as_str().to_string(), Value::String(s.to_string()));
        }
    }
    let collected = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| format!("read HTTP response body: {e}"))?;
    let body = String::from_utf8_lossy(&collected.to_bytes()).into_owned();
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

async fn drive_http1<IO>(
    io: IO,
    request: Request<Full<Bytes>>,
) -> Result<http::Response<hyper::body::Incoming>, String>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| format!("HTTP handshake: {e}"))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    sender
        .send_request(request)
        .await
        .map_err(|e| format!("HTTP send: {e}"))
}

fn tls_config(verify_ssl: bool) -> Arc<ClientConfig> {
    static VERIFIED: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    static INSECURE: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if verify_ssl {
        VERIFIED
            .get_or_init(|| {
                let mut roots = RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                Arc::new(
                    ClientConfig::builder_with_provider(Arc::new(
                        rustls::crypto::ring::default_provider(),
                    ))
                    .with_safe_default_protocol_versions()
                    .expect("rustls protocol versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
                )
            })
            .clone()
    } else {
        INSECURE
            .get_or_init(|| {
                Arc::new(
                    ClientConfig::builder_with_provider(Arc::new(
                        rustls::crypto::ring::default_provider(),
                    ))
                    .with_safe_default_protocol_versions()
                    .expect("rustls protocol versions")
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(NoVerify))
                    .with_no_client_auth(),
                )
            })
            .clone()
    }
}

#[derive(Debug)]
struct NoVerify;

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
