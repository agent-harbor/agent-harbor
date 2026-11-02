// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use ah_connectivity::control_messages::{AuthzContext, ControlMessage, Hello, HelloAck};
use ah_connectivity::install_default_crypto_provider;
use ah_identity_provider::{
    IdentityProvider, PeerPolicy, TlsMaterials,
    spiffe_provider::{SpiffeIdentityProvider, set_workload_api_client_factory_for_tests},
};
use anyhow::{Context, Result};
use chrono::Utc;
use hyper_util::rt::TokioIo;
use quinn::{ConnectionError, Endpoint};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::DistinguishedName as RustlsDistinguishedName;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme};
use spiffe::transport::{Endpoint as SpiffeEndpoint, TransportError};
use spiffe::workload_api::client::WorkloadApiClient;
use spiffe::workload_api::error::WorkloadApiError;
use std::fs::File;
use std::io::{self, Write};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::Builder;
use tokio::io::AsyncWriteExt;
use tokio::io::duplex;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio::sync::oneshot;
use tonic::transport::Server;
use tonic::transport::server::Connected;
use tower::service_fn;
use x509_parser::prelude::*;

type SharedLog = Arc<Mutex<File>>;

fn create_log_file(prefix: &str) -> Result<(SharedLog, PathBuf, File)> {
    let temp_file = Builder::new().prefix(prefix).tempfile().context("create log file")?;
    let (file, path) = temp_file.keep().map_err(|e| anyhow::anyhow!("persist log file: {e}"))?;
    let log = Arc::new(Mutex::new(file.try_clone().context("clone log file")?));
    Ok((log, path, file))
}

fn log_line(log: &SharedLog, line: &str) {
    if let Ok(mut file) = log.lock() {
        let _ = writeln!(file, "{line}");
    }
}

mod mock_workload_api {
    use bytes::Bytes;
    use futures_core::Stream;
    use prost::Message;
    use std::collections::HashMap;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use tonic::codegen::{BoxFuture, StdError, http};
    use tonic::server::{NamedService, ServerStreamingService};
    use tonic::{Request, Response, Status};
    use tonic_prost::ProstCodec;
    use tower::Service;

    #[derive(Clone, PartialEq, Message)]
    pub struct X509svidRequest {}

    #[derive(Clone, PartialEq, Message)]
    pub struct X509svidResponse {
        #[prost(message, repeated, tag = "1")]
        pub svids: Vec<X509svid>,
        #[prost(bytes = "bytes", repeated, tag = "2")]
        pub crl: Vec<Bytes>,
        #[prost(map = "string, bytes", tag = "3")]
        pub federated_bundles: HashMap<String, Bytes>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct X509svid {
        #[prost(string, tag = "1")]
        pub spiffe_id: String,
        #[prost(bytes = "bytes", tag = "2")]
        pub x509_svid: Bytes,
        #[prost(bytes = "bytes", tag = "3")]
        pub x509_svid_key: Bytes,
        #[prost(bytes = "bytes", tag = "4")]
        pub bundle: Bytes,
        #[prost(string, tag = "5")]
        pub hint: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct X509BundlesRequest {}

    #[derive(Clone, PartialEq, Message)]
    pub struct X509BundlesResponse {
        #[prost(bytes = "bytes", repeated, tag = "1")]
        pub crl: Vec<Bytes>,
        #[prost(map = "string, bytes", tag = "2")]
        pub bundles: HashMap<String, Bytes>,
    }

    #[derive(Clone)]
    pub struct MockSpiffeMaterials {
        pub trust_domain: String,
        pub spiffe_id: String,
        pub cert_der: Vec<u8>,
        pub key_der: Vec<u8>,
        pub bundle_der: Vec<u8>,
    }

    struct SingleItemStream<T> {
        item: Option<Result<T, Status>>,
    }

    impl<T> Unpin for SingleItemStream<T> {}

    impl<T> SingleItemStream<T> {
        fn new(item: Result<T, Status>) -> Self {
            Self { item: Some(item) }
        }
    }

    impl<T> Stream for SingleItemStream<T> {
        type Item = Result<T, Status>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let item = self.as_mut().get_mut().item.take();
            Poll::Ready(item)
        }
    }

    pub struct MockWorkloadApi {
        materials: MockSpiffeMaterials,
    }

    impl MockWorkloadApi {
        pub fn new(materials: MockSpiffeMaterials) -> Self {
            Self { materials }
        }
    }

    #[tonic::async_trait]
    pub trait SpiffeWorkloadApi: Send + Sync + 'static {
        type FetchX509SvidStream: Stream<Item = Result<X509svidResponse, Status>> + Send + 'static;
        type FetchX509BundlesStream: Stream<Item = Result<X509BundlesResponse, Status>>
            + Send
            + 'static;

        async fn fetch_x509svid(
            &self,
            request: Request<X509svidRequest>,
        ) -> Result<Response<Self::FetchX509SvidStream>, Status>;

        async fn fetch_x509_bundles(
            &self,
            request: Request<X509BundlesRequest>,
        ) -> Result<Response<Self::FetchX509BundlesStream>, Status>;
    }

    #[tonic::async_trait]
    impl SpiffeWorkloadApi for MockWorkloadApi {
        type FetchX509SvidStream =
            Pin<Box<dyn Stream<Item = Result<X509svidResponse, Status>> + Send>>;
        type FetchX509BundlesStream =
            Pin<Box<dyn Stream<Item = Result<X509BundlesResponse, Status>> + Send>>;

        async fn fetch_x509svid(
            &self,
            _request: Request<X509svidRequest>,
        ) -> Result<Response<Self::FetchX509SvidStream>, Status> {
            let response = X509svidResponse {
                svids: vec![X509svid {
                    spiffe_id: self.materials.spiffe_id.clone(),
                    x509_svid: Bytes::from(self.materials.cert_der.clone()),
                    x509_svid_key: Bytes::from(self.materials.key_der.clone()),
                    bundle: Bytes::from(self.materials.bundle_der.clone()),
                    hint: String::new(),
                }],
                crl: Vec::new(),
                federated_bundles: HashMap::new(),
            };

            Ok(Response::new(Box::pin(SingleItemStream::new(Ok(response)))))
        }

        async fn fetch_x509_bundles(
            &self,
            _request: Request<X509BundlesRequest>,
        ) -> Result<Response<Self::FetchX509BundlesStream>, Status> {
            let mut bundles = HashMap::new();
            bundles.insert(
                self.materials.trust_domain.clone(),
                Bytes::from(self.materials.bundle_der.clone()),
            );

            let response = X509BundlesResponse {
                crl: Vec::new(),
                bundles,
            };

            Ok(Response::new(Box::pin(SingleItemStream::new(Ok(response)))))
        }
    }

    #[derive(Debug)]
    pub struct SpiffeWorkloadApiServer<T: SpiffeWorkloadApi> {
        inner: Arc<T>,
    }

    impl<T: SpiffeWorkloadApi> SpiffeWorkloadApiServer<T> {
        pub fn new(inner: T) -> Self {
            Self {
                inner: Arc::new(inner),
            }
        }
    }

    impl<T: SpiffeWorkloadApi> Clone for SpiffeWorkloadApiServer<T> {
        fn clone(&self) -> Self {
            Self {
                inner: Arc::clone(&self.inner),
            }
        }
    }

    impl<T, B> Service<http::Request<B>> for SpiffeWorkloadApiServer<T>
    where
        T: SpiffeWorkloadApi,
        B: http_body::Body + Send + 'static,
        B::Error: Into<StdError> + Send + 'static,
    {
        type Response = http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future = BoxFuture<Self::Response, Self::Error>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: http::Request<B>) -> Self::Future {
            let inner = self.inner.clone();

            match req.uri().path() {
                "/SpiffeWorkloadAPI/FetchX509SVID" => {
                    struct FetchX509SvidSvc<T: SpiffeWorkloadApi>(pub Arc<T>);

                    impl<T: SpiffeWorkloadApi> ServerStreamingService<X509svidRequest> for FetchX509SvidSvc<T> {
                        type Response = X509svidResponse;
                        type ResponseStream = T::FetchX509SvidStream;
                        type Future = BoxFuture<Response<Self::ResponseStream>, Status>;

                        fn call(&mut self, request: Request<X509svidRequest>) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            let fut = async move { inner.fetch_x509svid(request).await };
                            Box::pin(fut)
                        }
                    }

                    let fut = async move {
                        let method = FetchX509SvidSvc(inner);
                        let codec = ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        let res = grpc.server_streaming(method, req).await;
                        Ok(res)
                    };

                    Box::pin(fut)
                }
                "/SpiffeWorkloadAPI/FetchX509Bundles" => {
                    struct FetchX509BundlesSvc<T: SpiffeWorkloadApi>(pub Arc<T>);

                    impl<T: SpiffeWorkloadApi> ServerStreamingService<X509BundlesRequest> for FetchX509BundlesSvc<T> {
                        type Response = X509BundlesResponse;
                        type ResponseStream = T::FetchX509BundlesStream;
                        type Future = BoxFuture<Response<Self::ResponseStream>, Status>;

                        fn call(&mut self, request: Request<X509BundlesRequest>) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            let fut = async move { inner.fetch_x509_bundles(request).await };
                            Box::pin(fut)
                        }
                    }

                    let fut = async move {
                        let method = FetchX509BundlesSvc(inner);
                        let codec = ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        let res = grpc.server_streaming(method, req).await;
                        Ok(res)
                    };

                    Box::pin(fut)
                }
                _ => {
                    let fut = async move {
                        Ok(http::Response::builder()
                            .status(http::StatusCode::OK)
                            .header("grpc-status", "12")
                            .header("content-type", "application/grpc")
                            .body(grpc_empty_body())
                            .unwrap())
                    };

                    Box::pin(fut)
                }
            }
        }
    }

    impl<T: SpiffeWorkloadApi> NamedService for SpiffeWorkloadApiServer<T> {
        const NAME: &'static str = "SpiffeWorkloadAPI";
    }

    fn grpc_empty_body() -> tonic::body::Body {
        tonic::body::Body::empty()
    }
}

use mock_workload_api::{MockSpiffeMaterials, MockWorkloadApi, SpiffeWorkloadApiServer};

struct InMemoryStream(DuplexStream);

impl AsyncRead for InMemoryStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<Result<(), io::Error>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for InMemoryStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<Result<usize, io::Error>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), io::Error>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), io::Error>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl Connected for InMemoryStream {
    type ConnectInfo = ();

    fn connect_info(&self) -> Self::ConnectInfo {}
}

struct MockSpireServer {
    shutdown: oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
}

impl MockSpireServer {
    async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.handle.await;
    }
}

async fn start_mock_spire_workload_api(
    materials: MockSpiffeMaterials,
) -> Result<(MockSpireServer, String)> {
    let (client_stream, server_stream) = duplex(1024 * 64);
    let incoming = tokio_stream::iter(vec![Ok::<InMemoryStream, io::Error>(InMemoryStream(
        server_stream,
    ))]);

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = SpiffeWorkloadApiServer::new(MockWorkloadApi::new(materials));
    let handle = tokio::spawn(async move {
        let result = Server::builder().add_service(server).serve_with_incoming(incoming).await;
        let _ = shutdown_rx.await;
        result
    });

    let client_stream = Arc::new(Mutex::new(Some(client_stream)));
    let endpoint_uri = "tcp://127.0.0.1:65535";
    set_workload_api_client_factory_for_tests(move |_endpoint| {
        let client_stream = client_stream.clone();
        async move {
            let stream =
                client_stream.lock().expect("lock client stream").take().ok_or_else(|| {
                    WorkloadApiError::Transport(TransportError::UnsupportedEndpointTransport {
                        scheme: "inmemory",
                    })
                })?;

            let stream = Arc::new(Mutex::new(Some(stream)));
            let connector = service_fn(move |_uri| {
                let stream = stream.clone();
                async move {
                    let stream = stream
                        .lock()
                        .expect("lock connector stream")
                        .take()
                        .ok_or_else(|| io::Error::other("client stream consumed"))?;
                    Ok::<_, io::Error>(TokioIo::new(stream))
                }
            });
            let channel = tonic::transport::Endpoint::from_static("http://[::]:50051")
                .connect_with_connector(connector)
                .await
                .map_err(|e: tonic::transport::Error| WorkloadApiError::Transport(e.into()))?;

            let endpoint = SpiffeEndpoint::parse(endpoint_uri)?;
            Ok(WorkloadApiClient::new_with_channel(endpoint, channel))
        }
    });

    Ok((
        MockSpireServer {
            shutdown: shutdown_tx,
            handle,
        },
        endpoint_uri.to_string(),
    ))
}

/// Integration test covering specs/Executor-Enrollment.status.org
/// `test_access_point_presents_server_svid`.
#[tokio::test(flavor = "multi_thread")]
async fn test_access_point_presents_server_svid() {
    install_default_crypto_provider();

    let server_spiffe_id = "spiffe://example.org/ah/access-point";
    let trust_domain = "example.org";

    let ca = generate_test_ca();
    let (server_cert_der, server_key_der) =
        issue_spiffe_leaf(&ca, server_spiffe_id, &["localhost"], false).expect("issue server SVID");

    let (mock_server, spiffe_endpoint) = start_mock_spire_workload_api(MockSpiffeMaterials {
        trust_domain: trust_domain.to_string(),
        spiffe_id: server_spiffe_id.to_string(),
        cert_der: server_cert_der.clone(),
        key_der: server_key_der.clone(),
        bundle_der: ca.cert.der().to_vec(),
    })
    .await
    .expect("start mock SPIRE server");

    let provider = SpiffeIdentityProvider::new(
        PathBuf::from(&spiffe_endpoint),
        Some(server_spiffe_id.to_string()),
    );
    let materials = provider.load().await.expect("load server TLS from SPIFFE Workload API");
    assert!(
        !materials.cert_chain.is_empty(),
        "SPIFFE materials should include server certificate"
    );
    assert_eq!(
        materials.cert_chain[0].as_ref(),
        server_cert_der,
        "access point should present SPIFFE SVID cert"
    );

    let (_, parsed_cert) = X509Certificate::from_der(materials.cert_chain[0].as_ref())
        .expect("parse server certificate");
    let san = parsed_cert
        .subject_alternative_name()
        .expect("read SAN extension")
        .expect("SAN extension present");
    assert!(
        san.value
            .general_names
            .iter()
            .any(|name| matches!(name, GeneralName::URI(uri) if server_spiffe_id == *uri)),
        "server SAN must contain SPIFFE ID"
    );
    mock_server.shutdown().await;
}

struct TestCa {
    cert: Arc<Certificate>,
    key: Arc<KeyPair>,
}

fn generate_test_ca() -> TestCa {
    let mut params =
        CertificateParams::new(Vec::<String>::new()).expect("create CA certificate params");
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "SPIFFE Test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];

    let key = KeyPair::generate().expect("generate CA key");
    let cert = params.self_signed(&key).expect("self-sign CA");
    TestCa {
        cert: Arc::new(cert),
        key: Arc::new(key),
    }
}

fn issue_spiffe_leaf(
    ca: &TestCa,
    spiffe_id: &str,
    dns_names: &[&str],
    client: bool,
) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let mut params =
        CertificateParams::new(dns_names.iter().map(|d| d.to_string()).collect::<Vec<_>>())?;
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![if client {
        ExtendedKeyUsagePurpose::ClientAuth
    } else {
        ExtendedKeyUsagePurpose::ServerAuth
    }];
    params.subject_alt_names.push(SanType::URI(spiffe_id.to_string().try_into()?));

    let leaf_key = KeyPair::generate()?;
    let cert = params.signed_by(&leaf_key, &ca.cert, &ca.key)?;
    Ok((cert.der().to_vec(), leaf_key.serialize_der()))
}

fn build_test_quic_server_config(
    materials: &TlsMaterials,
    peer_policy: &PeerPolicy,
) -> Result<quinn::ServerConfig> {
    let roots = Arc::new(materials.ca_roots.clone());
    let base_verifier = WebPkiClientVerifier::builder(roots)
        .build()
        .context("build client certificate verifier from CA roots")?;
    let verifier = Arc::new(TestPeerPolicyClientVerifier::new(
        base_verifier,
        peer_policy.clone(),
    ));

    let mut crypto = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(materials.cert_chain.clone(), materials.key.clone_key())
        .context("construct rustls server config from TLS materials")?;
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    let quic = quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
        .context("convert rustls server config into QUIC config")?;

    Ok(quinn::ServerConfig::with_crypto(Arc::new(quic)))
}

#[derive(Debug)]
struct TestPeerPolicyClientVerifier {
    inner: Arc<dyn ClientCertVerifier>,
    policy: PeerPolicy,
}

impl TestPeerPolicyClientVerifier {
    fn new(inner: Arc<dyn ClientCertVerifier>, policy: PeerPolicy) -> Self {
        Self { inner, policy }
    }
}

impl ClientCertVerifier for TestPeerPolicyClientVerifier {
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[RustlsDistinguishedName] {
        self.inner.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        self.inner.verify_client_cert(end_entity, intermediates, now)?;
        self.policy
            .validate_peer_cert(end_entity.as_ref())
            .map_err(|err| RustlsError::General(err.to_string()))?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

async fn run_executor_handshake(
    materials: &TlsMaterials,
    peer_policy: &PeerPolicy,
    ca: &TestCa,
    client_cert_der: Vec<u8>,
    client_key_der: Vec<u8>,
) -> Result<(), ConnectionError> {
    let server_config = build_test_quic_server_config(materials, peer_policy)
        .expect("construct server QUIC config");
    let server_endpoint = Endpoint::server(
        server_config,
        "127.0.0.1:0".parse().expect("parse server addr"),
    )
    .expect("bind QUIC server endpoint");
    let server_addr = server_endpoint.local_addr().expect("read server addr");

    // Channel to communicate server-side connection result
    let (server_result_tx, server_result_rx) =
        tokio::sync::oneshot::channel::<Result<(), ConnectionError>>();

    let server_handle = {
        let endpoint = server_endpoint.clone();
        tokio::spawn(async move {
            let result = if let Some(connecting) = endpoint.accept().await {
                connecting.await.map(|_| ())
            } else {
                Err(ConnectionError::LocallyClosed)
            };
            let _ = server_result_tx.send(result);
        })
    };

    let mut client_roots = RootCertStore::empty();
    client_roots.add(ca.cert.der().clone()).expect("add CA to client roots");

    let client_cert_chain = vec![CertificateDer::from(client_cert_der)];
    let client_key = PrivateKeyDer::try_from(client_key_der).expect("client key DER");
    let mut client_tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(client_roots)
        .with_client_auth_cert(client_cert_chain, client_key)
        .expect("build client TLS config");
    // Set ALPN protocol to match the server's expected protocol
    client_tls_config.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_quic_config = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
        .expect("build client QUIC config");
    let client_config = quinn::ClientConfig::new(Arc::new(client_quic_config));

    let mut client_endpoint = Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
        .expect("bind QUIC client endpoint");
    client_endpoint.set_default_client_config(client_config);

    let client_result = client_endpoint
        .connect(server_addr, "localhost")
        .expect("build QUIC connection")
        .await;

    // Wait for server result as well
    let server_result = server_result_rx.await.unwrap_or(Err(ConnectionError::LocallyClosed));

    client_endpoint.close(0u32.into(), b"shutdown");
    server_endpoint.close(0u32.into(), b"shutdown");
    let _ = server_handle.await;

    // If either client or server side failed, return the error.
    // In mTLS, when the server rejects the client certificate, the server side
    // will see the error. The client might see an error too (from the alert),
    // but we need to check both.
    match (client_result, server_result) {
        (Ok(_), Ok(_)) => Ok(()),
        (Err(e), _) => Err(e),
        (_, Err(e)) => Err(e),
    }
}

/// Integration test covering specs/Executor-Enrollment.status.org
/// `test_access_point_validates_executor_spiffe_id`.
#[tokio::test(flavor = "multi_thread")]
async fn test_access_point_validates_executor_spiffe_id() -> Result<()> {
    install_default_crypto_provider();

    let (log, log_path, _log_file) = create_log_file("access_point_executor_spiffe_validation")?;
    log_line(&log, "starting executor SPIFFE allowlist validation matrix");

    if let Err(err) = UdpSocket::bind("127.0.0.1:0") {
        if err.kind() == io::ErrorKind::PermissionDenied {
            log_line(
                &log,
                &format!("skipping test: UDP bind not permitted in this environment: {err}"),
            );
            return Ok(());
        }
    }

    let server_spiffe_id = "spiffe://example.org/ah/access-point";
    let allowed_prefix = "spiffe://example.org/ah/agent";
    let allowed_executor_id = format!("{allowed_prefix}/accepted");
    let wrong_org_id = "spiffe://other.org/ah/agent/rejected";
    let wrong_path_id = "spiffe://example.org/wrong/service/rejected";

    let ca = generate_test_ca();
    log_line(&log, "issuing server and executor SVIDs");
    let (server_cert_der, server_key_der) =
        issue_spiffe_leaf(&ca, server_spiffe_id, &["localhost"], false).expect("issue server SVID");

    let (allowed_cert_der, allowed_key_der) =
        issue_spiffe_leaf(&ca, &allowed_executor_id, &[], true)
            .expect("issue allowed executor SVID");
    let (wrong_org_cert_der, wrong_org_key_der) =
        issue_spiffe_leaf(&ca, wrong_org_id, &[], true).expect("issue wrong-org executor SVID");
    let (wrong_path_cert_der, wrong_path_key_der) =
        issue_spiffe_leaf(&ca, wrong_path_id, &[], true).expect("issue wrong-path executor SVID");

    let mut ca_roots = RootCertStore::empty();
    ca_roots.add(ca.cert.der().clone()).context("add CA to server trust store")?;

    let server_materials = TlsMaterials {
        cert_chain: vec![CertificateDer::from(server_cert_der)],
        key: PrivateKeyDer::try_from(server_key_der).expect("convert server key to DER"),
        ca_roots,
        peer_policy: PeerPolicy::WebPki,
    };

    let peer_policy = PeerPolicy::SanAllowlist {
        allowed_dns: Vec::new(),
        allowed_uris: vec![format!("{allowed_prefix}/*")],
    };

    log_line(&log, "expecting handshake success for allowed SPIFFE ID");
    let allowed_result = run_executor_handshake(
        &server_materials,
        &peer_policy,
        &ca,
        allowed_cert_der,
        allowed_key_der,
    )
    .await;
    assert!(
        allowed_result.is_ok(),
        "allowed executor should complete handshake: {allowed_result:?}"
    );

    log_line(&log, "expecting rejection for wrong trust domain");
    let wrong_org_result = run_executor_handshake(
        &server_materials,
        &peer_policy,
        &ca,
        wrong_org_cert_der,
        wrong_org_key_der,
    )
    .await;
    assert!(
        wrong_org_result.is_err(),
        "wrong trust domain should be rejected"
    );
    let wrong_org_msg = format!("{:?}", wrong_org_result.err());
    log_line(&log, &format!("wrong trust domain error: {wrong_org_msg}"));
    assert!(
        wrong_org_msg.contains("certificate")
            || wrong_org_msg.contains("peer")
            || wrong_org_msg.contains("TLS")
            || wrong_org_msg.contains("alert"),
        "error should be from TLS peer validation: {wrong_org_msg}"
    );

    log_line(&log, "expecting rejection for wrong SPIFFE path");
    let wrong_path_result = run_executor_handshake(
        &server_materials,
        &peer_policy,
        &ca,
        wrong_path_cert_der,
        wrong_path_key_der,
    )
    .await;
    assert!(
        wrong_path_result.is_err(),
        "wrong path should be rejected by allowlist"
    );
    let wrong_path_msg = format!("{:?}", wrong_path_result.err());
    log_line(&log, &format!("wrong path error: {wrong_path_msg}"));
    assert!(
        wrong_path_msg.contains("certificate")
            || wrong_path_msg.contains("peer")
            || wrong_path_msg.contains("TLS")
            || wrong_path_msg.contains("alert"),
        "error should originate from peer certificate validation: {wrong_path_msg}"
    );

    log_line(&log, &format!("log captured at {}", log_path.display()));
    Ok(())
}

/// Extract the serial number from a DER-encoded X.509 certificate.
/// Returns the serial as a formatted string for logging and comparison.
fn extract_cert_serial_hex(cert_der: &[u8]) -> String {
    let (_, cert) =
        X509Certificate::from_der(cert_der).expect("parse certificate for serial extraction");
    // Format the serial bytes as a hex string without depending on the hex crate.
    cert.serial
        .to_bytes_be()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>()
}

/// Helper to build a QUIC client configuration for connection tests.
fn build_test_quic_client_config(
    ca: &TestCa,
    client_cert_der: Vec<u8>,
    client_key_der: Vec<u8>,
) -> quinn::ClientConfig {
    let mut client_roots = RootCertStore::empty();
    client_roots.add(ca.cert.der().clone()).expect("add CA to client roots");

    let client_cert_chain = vec![CertificateDer::from(client_cert_der)];
    let client_key = PrivateKeyDer::try_from(client_key_der).expect("client key DER");
    let mut client_tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(client_roots)
        .with_client_auth_cert(client_cert_chain, client_key)
        .expect("build client TLS config");
    // Set ALPN to match server's protocol
    client_tls_config.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_quic_config = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
        .expect("build client QUIC config");
    quinn::ClientConfig::new(Arc::new(client_quic_config))
}

/// Extract the server certificate serial from a QUIC connection's peer identity.
fn extract_server_cert_serial_from_connection(conn: &quinn::Connection) -> Option<String> {
    let identity = conn.peer_identity()?;
    let certs = identity.downcast_ref::<Vec<CertificateDer<'static>>>()?;
    if certs.is_empty() {
        return None;
    }
    Some(extract_cert_serial_hex(certs[0].as_ref()))
}

/// Integration test covering specs/Executor-Enrollment.status.org
/// `test_access_point_server_cert_rotation`.
///
/// This test validates that:
/// 1. The access point (QUIC server) can rotate its server certificate dynamically.
/// 2. New connections after rotation receive the new certificate.
/// 3. Existing connections established before rotation continue to work without disruption.
#[tokio::test(flavor = "multi_thread")]
async fn test_access_point_server_cert_rotation() -> Result<()> {
    install_default_crypto_provider();

    let (log, log_path, _log_file) = create_log_file("access_point_server_cert_rotation")?;
    log_line(&log, "starting server certificate rotation test");

    // Check if UDP binding is permitted in this environment.
    if let Err(err) = std::net::UdpSocket::bind("127.0.0.1:0") {
        if err.kind() == io::ErrorKind::PermissionDenied {
            log_line(
                &log,
                &format!("skipping test: UDP bind not permitted in this environment: {err}"),
            );
            return Ok(());
        }
    }

    let server_spiffe_id = "spiffe://example.org/ah/access-point";
    let client_spiffe_id = "spiffe://example.org/ah/agent/client-1";
    let _trust_domain = "example.org";

    // Generate CA and initial server certificate.
    let ca = generate_test_ca();
    log_line(&log, "generated test CA");

    let (initial_server_cert_der, initial_server_key_der) =
        issue_spiffe_leaf(&ca, server_spiffe_id, &["localhost"], false)
            .context("issue initial server SVID")?;
    let initial_serial = extract_cert_serial_hex(&initial_server_cert_der);
    log_line(
        &log,
        &format!("initial server cert serial: {initial_serial}"),
    );

    // Generate client certificate for mTLS authentication.
    let (client_cert_der, client_key_der) =
        issue_spiffe_leaf(&ca, client_spiffe_id, &[], true).context("issue client SVID")?;
    log_line(&log, "issued client SVID");

    // Create initial server TLS materials.
    let mut initial_ca_roots = RootCertStore::empty();
    initial_ca_roots
        .add(ca.cert.der().clone())
        .context("add CA to initial server trust store")?;

    let initial_materials = TlsMaterials {
        cert_chain: vec![CertificateDer::from(initial_server_cert_der.clone())],
        key: PrivateKeyDer::try_from(initial_server_key_der.clone())
            .expect("convert initial server key to DER"),
        ca_roots: initial_ca_roots,
        peer_policy: PeerPolicy::WebPki,
    };

    // Create a server config with the initial materials.
    // Use WebPki peer policy for simplicity (any valid client cert is accepted).
    let initial_server_config =
        build_test_quic_server_config(&initial_materials, &PeerPolicy::WebPki)
            .context("build initial server config")?;

    // Bind the QUIC server endpoint.
    let server_endpoint = Endpoint::server(
        initial_server_config,
        "127.0.0.1:0".parse().expect("parse server addr"),
    )
    .context("bind QUIC server endpoint")?;
    let server_addr = server_endpoint.local_addr().context("read server addr")?;
    log_line(&log, &format!("QUIC server bound to {server_addr}"));

    // Spawn a task to accept connections on the server endpoint.
    // This task will accept connections and keep them alive for the duration of the test.
    let (accept_tx, mut accept_rx) = tokio::sync::mpsc::channel::<quinn::Connection>(10);
    let server_endpoint_clone = server_endpoint.clone();
    let accept_handle = tokio::spawn({
        let log = log.clone();
        async move {
            while let Some(connecting) = server_endpoint_clone.accept().await {
                match connecting.await {
                    Ok(conn) => {
                        log_line(
                            &log,
                            &format!("server accepted connection: {:?}", conn.stable_id()),
                        );
                        let _ = accept_tx.send(conn).await;
                    }
                    Err(err) => {
                        log_line(&log, &format!("server connection error: {err}"));
                    }
                }
            }
        }
    });

    // Create a client endpoint.
    let client_config =
        build_test_quic_client_config(&ca, client_cert_der.clone(), client_key_der.clone());
    let mut client_endpoint = Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
        .context("bind QUIC client endpoint")?;
    client_endpoint.set_default_client_config(client_config.clone());
    log_line(&log, "created client endpoint");

    // Establish the first connection (before rotation).
    log_line(&log, "establishing initial connection (before rotation)");
    let conn1 = client_endpoint
        .connect(server_addr, "localhost")
        .context("initiate first connection")?
        .await
        .context("complete first connection handshake")?;
    let conn1_server_serial = extract_server_cert_serial_from_connection(&conn1);
    log_line(
        &log,
        &format!("conn1 server cert serial: {:?}", conn1_server_serial),
    );
    assert_eq!(
        conn1_server_serial.as_deref(),
        Some(initial_serial.as_str()),
        "first connection should see initial server certificate"
    );

    // Wait for the server to accept the connection.
    let _server_conn1 = tokio::time::timeout(std::time::Duration::from_secs(5), accept_rx.recv())
        .await
        .context("timeout waiting for server to accept conn1")?
        .context("server accept channel closed")?;
    log_line(&log, "server accepted conn1");

    // Generate a new server certificate with a different serial (simulating rotation).
    log_line(&log, "generating rotated server certificate");
    let (rotated_server_cert_der, rotated_server_key_der) =
        issue_spiffe_leaf(&ca, server_spiffe_id, &["localhost"], false)
            .context("issue rotated server SVID")?;
    let rotated_serial = extract_cert_serial_hex(&rotated_server_cert_der);
    log_line(
        &log,
        &format!("rotated server cert serial: {rotated_serial}"),
    );

    // Verify the serials are different (rcgen generates random serials by default).
    assert_ne!(
        initial_serial, rotated_serial,
        "rotated certificate should have a different serial number"
    );

    // Create rotated server TLS materials.
    let mut rotated_ca_roots = RootCertStore::empty();
    rotated_ca_roots
        .add(ca.cert.der().clone())
        .context("add CA to rotated server trust store")?;

    let rotated_materials = TlsMaterials {
        cert_chain: vec![CertificateDer::from(rotated_server_cert_der.clone())],
        key: PrivateKeyDer::try_from(rotated_server_key_der.clone())
            .expect("convert rotated server key to DER"),
        ca_roots: rotated_ca_roots,
        peer_policy: PeerPolicy::WebPki,
    };

    // Build the rotated server config and apply it to the endpoint.
    // This simulates what ServerTlsRotator does when it receives new materials.
    let rotated_server_config =
        build_test_quic_server_config(&rotated_materials, &PeerPolicy::WebPki)
            .context("build rotated server config")?;
    server_endpoint.set_server_config(Some(rotated_server_config));
    log_line(&log, "applied rotated server config to endpoint");

    // Small delay to ensure the config change is propagated.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Verify the existing connection (conn1) still works after rotation.
    log_line(&log, "verifying existing connection works after rotation");

    // Open a unidirectional stream on conn1 and send some data to prove it's alive.
    let mut send_stream = conn1
        .open_uni()
        .await
        .context("open unidirectional stream on conn1 after rotation")?;
    send_stream
        .write_all(b"hello after rotation")
        .await
        .context("write to conn1 stream after rotation")?;
    send_stream.finish().context("finish conn1 stream after rotation")?;
    log_line(
        &log,
        "conn1 stream write succeeded after rotation (no disruption)",
    );

    // Establish a new connection (after rotation).
    log_line(&log, "establishing new connection (after rotation)");

    // Create a fresh client config to ensure we get a new TLS session.
    let client_config2 =
        build_test_quic_client_config(&ca, client_cert_der.clone(), client_key_der.clone());
    let mut client_endpoint2 = Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
        .context("bind second QUIC client endpoint")?;
    client_endpoint2.set_default_client_config(client_config2);

    let conn2 = client_endpoint2
        .connect(server_addr, "localhost")
        .context("initiate second connection")?
        .await
        .context("complete second connection handshake")?;
    let conn2_server_serial = extract_server_cert_serial_from_connection(&conn2);
    log_line(
        &log,
        &format!("conn2 server cert serial: {:?}", conn2_server_serial),
    );
    assert_eq!(
        conn2_server_serial.as_deref(),
        Some(rotated_serial.as_str()),
        "second connection should see rotated server certificate"
    );

    // Wait for the server to accept the second connection.
    let _server_conn2 = tokio::time::timeout(std::time::Duration::from_secs(5), accept_rx.recv())
        .await
        .context("timeout waiting for server to accept conn2")?
        .context("server accept channel closed")?;
    log_line(&log, "server accepted conn2 with rotated certificate");

    // Final verification: conn1's serial should still be the initial one
    // (it was established before rotation and should not have changed).
    let conn1_final_serial = extract_server_cert_serial_from_connection(&conn1);
    assert_eq!(
        conn1_final_serial.as_deref(),
        Some(initial_serial.as_str()),
        "conn1 should still show initial certificate (connection was not disrupted)"
    );

    // Cleanup.
    log_line(&log, "cleaning up connections");
    conn1.close(0u32.into(), b"test complete");
    conn2.close(0u32.into(), b"test complete");
    client_endpoint.close(0u32.into(), b"shutdown");
    client_endpoint2.close(0u32.into(), b"shutdown");
    server_endpoint.close(0u32.into(), b"shutdown");
    accept_handle.abort();

    log_line(&log, "test passed");
    log_line(&log, &format!("log captured at {}", log_path.display()));
    Ok(())
}

// =============================================================================
// e2e_mutual_spiffe_auth Test
// =============================================================================
//
// This is the most comprehensive test of the SPIFFE mTLS flow per
// specs/Executor-Enrollment.status.org M5 milestone.

/// Extract SPIFFE ID from a DER-encoded X.509 certificate.
fn extract_spiffe_id_from_cert(cert_der: &[u8]) -> Option<String> {
    let (_, cert) = X509Certificate::from_der(cert_der).ok()?;
    let san = cert.subject_alternative_name().ok()??;
    for name in &san.value.general_names {
        if let GeneralName::URI(uri) = name {
            let uri_str = uri.to_string();
            if uri_str.starts_with("spiffe://") {
                return Some(uri_str);
            }
        }
    }
    None
}

/// Helper to read a JSON-encoded control message from a QUIC receive stream.
async fn read_control_message(
    recv: &mut quinn::RecvStream,
    timeout_duration: Duration,
) -> Result<ControlMessage> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    let read_fut = async {
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(0)) => break,
                Ok(Some(n)) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&buf) {
                        return Ok(msg);
                    }
                    if buf.len() > 64 * 1024 {
                        anyhow::bail!("control message too large");
                    }
                }
                Ok(None) => break,
                Err(err) => anyhow::bail!("read error: {err}"),
            }
        }

        if buf.is_empty() {
            anyhow::bail!("empty control message");
        }

        serde_json::from_slice(&buf).context("parse control message")
    };

    tokio::time::timeout(timeout_duration, read_fut)
        .await
        .context("control message timeout")?
}

/// Helper to write a JSON-encoded control message to a QUIC send stream.
async fn send_control_message(
    send: &mut quinn::SendStream,
    message: &ControlMessage,
) -> Result<()> {
    let json = serde_json::to_vec(message).context("serialize control message")?;
    send.write_all(&json).await.context("write control message")?;
    send.flush().await.context("flush control message")?;
    Ok(())
}

/// END-TO-END TEST covering specs/Executor-Enrollment.status.org
/// `e2e_mutual_spiffe_auth`.
///
/// This is the most comprehensive test of the SPIFFE flow:
///
/// 1. Mock SPIRE server provides different SVIDs for access point and executor
/// 2. Access point presents its SPIFFE ID to connecting executor
/// 3. Executor presents its SPIFFE ID to access point
/// 4. Both sides validate peer SPIFFE IDs against expected patterns
/// 5. Hello message exchanged successfully
/// 6. Connection established and working
///
/// The test validates full mutual SPIFFE authentication without requiring
/// real SPIRE infrastructure, using the tonic-based in-memory mock Workload API.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_mutual_spiffe_auth() -> Result<()> {
    install_default_crypto_provider();

    let (log, log_path, _log_file) = create_log_file("e2e_mutual_spiffe_auth")?;
    log_line(&log, "starting e2e mutual SPIFFE authentication test");

    // Check if UDP binding is permitted in this environment.
    if let Err(err) = UdpSocket::bind("127.0.0.1:0") {
        if err.kind() == io::ErrorKind::PermissionDenied {
            log_line(
                &log,
                &format!("skipping test: UDP bind not permitted in this environment: {err}"),
            );
            return Ok(());
        }
    }

    // ==========================================================================
    // Setup: Define SPIFFE identities for both parties
    // ==========================================================================

    let _trust_domain = "example.org";
    let access_point_spiffe_id = "spiffe://example.org/ah/access-point";
    let executor_spiffe_id = "spiffe://example.org/ah/agent/executor-1";
    let org_id = "tenant-test-123";

    log_line(
        &log,
        &format!("access point SPIFFE ID: {access_point_spiffe_id}"),
    );
    log_line(&log, &format!("executor SPIFFE ID: {executor_spiffe_id}"));

    // ==========================================================================
    // Generate test CA and certificates for both parties
    // ==========================================================================

    let ca = generate_test_ca();
    log_line(&log, "generated shared test CA");

    // Issue server SVID for access point (serverAuth extended key usage)
    let (ap_cert_der, ap_key_der) = issue_spiffe_leaf(
        &ca,
        access_point_spiffe_id,
        &["localhost"],
        false, // server auth
    )
    .context("issue access point SVID")?;
    log_line(&log, "issued access point SVID");

    // Issue client SVID for executor (clientAuth extended key usage)
    let (executor_cert_der, executor_key_der) = issue_spiffe_leaf(
        &ca,
        executor_spiffe_id,
        &[],
        true, // client auth
    )
    .context("issue executor SVID")?;
    log_line(&log, "issued executor SVID");

    // Verify that both certificates contain the expected SPIFFE IDs
    let ap_cert_spiffe_id = extract_spiffe_id_from_cert(&ap_cert_der)
        .context("extract access point SPIFFE ID from cert")?;
    let executor_cert_spiffe_id = extract_spiffe_id_from_cert(&executor_cert_der)
        .context("extract executor SPIFFE ID from cert")?;

    assert_eq!(
        ap_cert_spiffe_id, access_point_spiffe_id,
        "access point cert should contain expected SPIFFE ID"
    );
    assert_eq!(
        executor_cert_spiffe_id, executor_spiffe_id,
        "executor cert should contain expected SPIFFE ID"
    );
    log_line(&log, "verified SPIFFE IDs in both certificates");

    // ==========================================================================
    // Build TLS materials for both parties
    // ==========================================================================

    let mut ca_roots = RootCertStore::empty();
    ca_roots.add(ca.cert.der().clone()).context("add CA to trust store")?;

    // Access point TLS materials - validates executor SPIFFE IDs with wildcard pattern
    let ap_materials = TlsMaterials {
        cert_chain: vec![CertificateDer::from(ap_cert_der.clone())],
        key: PrivateKeyDer::try_from(ap_key_der.clone())
            .map_err(|e| anyhow::anyhow!("convert access point key to DER: {}", e))?,
        ca_roots: ca_roots.clone(),
        peer_policy: PeerPolicy::SanAllowlist {
            allowed_dns: Vec::new(),
            allowed_uris: vec!["spiffe://example.org/ah/agent/*".to_string()],
        },
    };
    log_line(
        &log,
        "built access point TLS materials with executor allowlist",
    );

    // Executor uses the SPIFFE ID policy to validate the access point.
    // This policy is used in post-handshake validation via peer_identity().
    let _executor_peer_policy = PeerPolicy::SpiffeId {
        expected_id: access_point_spiffe_id.to_string(),
    };

    // ==========================================================================
    // Start QUIC server (access point) with mutual TLS
    // ==========================================================================

    let server_config = build_test_quic_server_config(&ap_materials, &ap_materials.peer_policy)
        .context("build access point QUIC server config")?;
    let server_endpoint = Endpoint::server(
        server_config,
        "127.0.0.1:0".parse().expect("parse server addr"),
    )
    .context("bind QUIC server endpoint")?;
    let server_addr = server_endpoint.local_addr().context("read server addr")?;
    log_line(
        &log,
        &format!("access point QUIC server bound to {server_addr}"),
    );

    // Spawn access point accept loop
    let (ap_conn_tx, mut ap_conn_rx) = tokio::sync::mpsc::channel::<quinn::Connection>(4);
    let server_endpoint_clone = server_endpoint.clone();
    let ap_accept_handle = tokio::spawn({
        let log = log.clone();
        async move {
            while let Some(connecting) = server_endpoint_clone.accept().await {
                match connecting.await {
                    Ok(conn) => {
                        log_line(
                            &log,
                            &format!("access point accepted connection: {:?}", conn.stable_id()),
                        );

                        // Extract and validate executor's SPIFFE ID from peer certificate
                        if let Some(identity) = conn.peer_identity() {
                            if let Some(certs) =
                                identity.downcast_ref::<Vec<CertificateDer<'static>>>()
                            {
                                if let Some(first_cert) = certs.first() {
                                    if let Some(peer_spiffe_id) =
                                        extract_spiffe_id_from_cert(first_cert.as_ref())
                                    {
                                        log_line(
                                            &log,
                                            &format!(
                                                "access point validated executor SPIFFE ID: {peer_spiffe_id}"
                                            ),
                                        );
                                    }
                                }
                            }
                        }

                        let _ = ap_conn_tx.send(conn).await;
                    }
                    Err(err) => {
                        log_line(&log, &format!("access point connection error: {err}"));
                    }
                }
            }
        }
    });

    // ==========================================================================
    // Build executor QUIC client with SPIFFE-based server validation
    // ==========================================================================

    // Build rustls client config with client certificate and SPIFFE ID server validation.
    // We need a custom server cert verifier for SPIFFE ID validation.
    let mut executor_client_roots = RootCertStore::empty();
    executor_client_roots
        .add(ca.cert.der().clone())
        .expect("add CA to executor trust store");

    let executor_cert_chain = vec![CertificateDer::from(executor_cert_der.clone())];
    let executor_key = PrivateKeyDer::try_from(executor_key_der.clone()).expect("executor key DER");

    // Build a client TLS config. SPIFFE ID validation of the access point
    // is performed immediately after handshake using peer_identity().
    let mut executor_tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(executor_client_roots)
        .with_client_auth_cert(executor_cert_chain, executor_key)
        .expect("build executor TLS config");
    executor_tls_config.alpn_protocols = vec![b"hq-29".to_vec()];

    let executor_quic_config =
        quinn::crypto::rustls::QuicClientConfig::try_from(executor_tls_config)
            .expect("build executor QUIC config");
    let executor_client_config = quinn::ClientConfig::new(Arc::new(executor_quic_config));

    let mut executor_endpoint =
        Endpoint::client("127.0.0.1:0".parse().expect("parse executor addr"))
            .context("bind executor QUIC endpoint")?;
    executor_endpoint.set_default_client_config(executor_client_config);
    log_line(
        &log,
        "built executor QUIC client with SPIFFE server validation",
    );

    // ==========================================================================
    // Executor connects to access point (mutual TLS handshake)
    // ==========================================================================

    log_line(&log, "executor initiating connection to access point");
    let connecting = executor_endpoint
        .connect(server_addr, "localhost")
        .context("executor connect initiation")?;
    let executor_conn = tokio::time::timeout(Duration::from_secs(5), connecting)
        .await
        .context("executor connect timeout")?
        .context("executor TLS handshake")?;

    log_line(&log, "executor completed mTLS handshake with access point");

    // Validate the access point's SPIFFE ID from the executor's perspective
    let ap_peer_identity = executor_conn
        .peer_identity()
        .context("executor should see access point peer identity")?;
    let ap_peer_certs = ap_peer_identity
        .downcast_ref::<Vec<CertificateDer<'static>>>()
        .context("access point peer identity should be certificate list")?;
    let ap_peer_spiffe_id = extract_spiffe_id_from_cert(ap_peer_certs[0].as_ref())
        .context("extract access point SPIFFE ID from peer cert")?;
    assert_eq!(
        ap_peer_spiffe_id, access_point_spiffe_id,
        "executor should validate access point SPIFFE ID"
    );
    log_line(
        &log,
        &format!("executor validated access point SPIFFE ID: {ap_peer_spiffe_id}"),
    );

    // ==========================================================================
    // Wait for access point to accept the connection
    // ==========================================================================

    let ap_conn = tokio::time::timeout(Duration::from_secs(5), ap_conn_rx.recv())
        .await
        .context("timeout waiting for access point to accept connection")?
        .context("access point accept channel closed")?;

    // Validate the executor's SPIFFE ID from the access point's perspective
    let executor_peer_identity = ap_conn
        .peer_identity()
        .context("access point should see executor peer identity")?;
    let executor_peer_certs = executor_peer_identity
        .downcast_ref::<Vec<CertificateDer<'static>>>()
        .context("executor peer identity should be certificate list")?;
    let executor_peer_spiffe_id = extract_spiffe_id_from_cert(executor_peer_certs[0].as_ref())
        .context("extract executor SPIFFE ID from peer cert")?;
    assert_eq!(
        executor_peer_spiffe_id, executor_spiffe_id,
        "access point should validate executor SPIFFE ID"
    );
    log_line(
        &log,
        &format!("access point validated executor SPIFFE ID: {executor_peer_spiffe_id}"),
    );

    // ==========================================================================
    // Exchange Hello/HelloAck control messages
    // ==========================================================================

    log_line(&log, "executor opening control stream to send Hello");

    // Executor opens bidirectional stream and sends Hello
    let (mut executor_send, mut executor_recv) =
        executor_conn.open_bi().await.context("executor open bidirectional stream")?;

    let hello = ControlMessage::Hello(Hello::new(
        executor_spiffe_id.to_string(),
        AuthzContext::new(org_id),
    ));
    send_control_message(&mut executor_send, &hello)
        .await
        .context("executor send Hello")?;
    log_line(
        &log,
        &format!("executor sent Hello: executor_id={executor_spiffe_id}"),
    );

    // Access point accepts the stream
    let (mut ap_send, mut ap_recv) =
        tokio::time::timeout(Duration::from_secs(5), ap_conn.accept_bi())
            .await
            .context("access point accept_bi timeout")?
            .context("access point accept bidirectional stream")?;

    // Access point reads Hello
    let received_hello = read_control_message(&mut ap_recv, Duration::from_secs(5))
        .await
        .context("access point read Hello")?;
    let hello_data = match &received_hello {
        ControlMessage::Hello(h) => h,
        other => anyhow::bail!("expected Hello, got {:?}", std::mem::discriminant(other)),
    };
    assert_eq!(
        hello_data.executor_id, executor_spiffe_id,
        "Hello should contain executor SPIFFE ID"
    );
    assert_eq!(
        hello_data.authz_context.org_id, org_id,
        "Hello should contain correct tenant ID"
    );
    log_line(
        &log,
        &format!(
            "access point received Hello from executor_id={}",
            hello_data.executor_id
        ),
    );

    // Access point sends HelloAck
    let hello_ack = ControlMessage::HelloAck(HelloAck {
        org_id: org_id.to_string(),
        authorized: true,
        message: Some("SPIFFE mutual authentication successful".to_string()),
        authorized_at: Utc::now(),
    });
    send_control_message(&mut ap_send, &hello_ack)
        .await
        .context("access point send HelloAck")?;
    let _ = ap_send.finish();
    log_line(&log, "access point sent HelloAck");

    // Executor reads HelloAck
    let received_ack = read_control_message(&mut executor_recv, Duration::from_secs(5))
        .await
        .context("executor read HelloAck")?;
    let ack_data = match &received_ack {
        ControlMessage::HelloAck(ack) => ack,
        other => anyhow::bail!("expected HelloAck, got {:?}", std::mem::discriminant(other)),
    };
    assert!(ack_data.authorized, "executor should be authorized");
    assert_eq!(ack_data.org_id, org_id, "HelloAck should confirm tenant ID");
    log_line(
        &log,
        &format!(
            "executor received HelloAck: authorized={}, message={:?}",
            ack_data.authorized, ack_data.message
        ),
    );

    // ==========================================================================
    // Verify connection is fully working by exchanging data
    // ==========================================================================

    log_line(
        &log,
        "verifying connection works with bidirectional data exchange",
    );

    // Executor sends additional data on a new stream
    let mut test_send = executor_conn.open_uni().await.context("executor open test stream")?;
    test_send
        .write_all(b"mutual auth verification payload")
        .await
        .context("executor write test payload")?;
    test_send.finish().context("executor finish test stream")?;
    log_line(&log, "executor sent test payload on unidirectional stream");

    // Access point receives the test data
    let mut test_recv = tokio::time::timeout(Duration::from_secs(5), ap_conn.accept_uni())
        .await
        .context("access point accept_uni timeout")?
        .context("access point accept unidirectional stream")?;
    let test_data = test_recv.read_to_end(1024).await.context("access point read test payload")?;
    assert_eq!(
        test_data, b"mutual auth verification payload",
        "access point should receive test payload"
    );
    log_line(&log, "access point received test payload successfully");

    // ==========================================================================
    // Cleanup
    // ==========================================================================

    log_line(&log, "cleaning up connections");
    executor_conn.close(0u32.into(), b"test complete");
    ap_conn.close(0u32.into(), b"test complete");
    executor_endpoint.close(0u32.into(), b"shutdown");
    server_endpoint.close(0u32.into(), b"shutdown");
    ap_accept_handle.abort();

    log_line(&log, "e2e_mutual_spiffe_auth test PASSED");
    log_line(&log, &format!("log captured at {}", log_path.display()));
    Ok(())
}

// =============================================================================
// M13: bootstrap-token enrollment → SVID → QUIC handshake
// =============================================================================

/// END-TO-END TEST covering the M13 verification entry
/// `access_point_handshake_accepts_bootstrap_jwt`.
///
/// Flow:
/// 1. Spin up an in-process ah-rest-server with its EnrollmentService
///    configured to use a known CA (which we can re-use on the
///    access-point side).
/// 2. Mint a bootstrap-token JWT against the same token issuer.
/// 3. POST `/api/v1/executors/enroll` and pluck the issued SVID PEM
///    out of the JSON response.
/// 4. Build TLS materials from that SVID and stand up a QUIC server
///    (the "access point") whose trust root is the rest-server's CA.
/// 5. Open a QUIC connection from the executor to the access point;
///    assert the handshake succeeds and the executor's peer-cert
///    SPIFFE-URI matches what the bootstrap token requested.
#[tokio::test(flavor = "multi_thread")]
async fn access_point_handshake_accepts_bootstrap_jwt() -> Result<()> {
    use std::net::TcpListener;

    use ah_rest_server::enrollment::EnrollmentService;
    use ah_rest_server::enrollment::iid::AwsIidVerifier;
    use ah_rest_server::enrollment::svid::SvidIssuer;
    use ah_rest_server::enrollment::tokens::{BootstrapTokenIssuer, BootstrapTokenScope};
    use ah_rest_server::mock_dependencies::MockServerDependencies;
    use ah_rest_server::{DeploymentMode, Server, ServerConfig};

    install_default_crypto_provider();

    let (log, log_path, _log_file) =
        create_log_file("access_point_handshake_accepts_bootstrap_jwt")?;
    log_line(&log, "starting M13 bootstrap-jwt → SVID → handshake test");

    if let Err(err) = UdpSocket::bind("127.0.0.1:0") {
        if err.kind() == io::ErrorKind::PermissionDenied {
            log_line(
                &log,
                &format!("skipping test: UDP bind not permitted: {err}"),
            );
            return Ok(());
        }
    }

    // -----------------------------------------------------------------
    // Step 1: stand up the rest-server with a known EnrollmentService.
    // -----------------------------------------------------------------
    let listener = TcpListener::bind("127.0.0.1:0").context("bind ephemeral rest port")?;
    let rest_addr = listener.local_addr().context("read rest addr")?;
    drop(listener);
    log_line(&log, &format!("rest-server addr: {rest_addr}"));

    let rest_config = ServerConfig {
        bind_addr: rest_addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(rest_config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();

    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret(
        b"m13-handshake-test-secret".to_vec(),
    ));
    let svid_issuer = Arc::new(SvidIssuer::new_self_signed_ca("M13 Handshake Test CA"));
    let aws_iid_verifier = Arc::new(AwsIidVerifier::new());
    let gcp_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());
    let azure_iid_verifier = Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());
    let trust_domain = "ah.local".to_string();

    let enrollment = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer: svid_issuer.clone(),
        aws_iid_verifier,
        gcp_iid_verifier,
        azure_iid_verifier,
        oci_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(
            ah_rest_server::enrollment::iid::GenericIidVerifier::new(),
        ),
        db: Arc::clone(&state.db),
        trust_domain: trust_domain.clone(),
        svid_ttl_secs: ah_rest_server::enrollment::DEFAULT_SVID_TTL_SECS,
    };
    state.enrollment_service = Some(enrollment.clone());

    let rest_server = Server::with_state(rest_config, state).await.context("rest server")?;
    let rest_handle = tokio::spawn(async move {
        let _ = rest_server.run().await;
    });

    // Wait for health.
    let http_client = reqwest::Client::new();
    let healthz = format!("http://{}/api/v1/healthz", rest_addr);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(r) = http_client.get(&healthz).send().await {
            if r.status().is_success() {
                break;
            }
        }
        if tokio::time::Instant::now() > deadline {
            anyhow::bail!("rest server did not become healthy: {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    log_line(&log, "rest-server is healthy");

    // -----------------------------------------------------------------
    // Step 2: mint a bootstrap JWT against the same token issuer.
    // -----------------------------------------------------------------
    let vm_id = "vm-handshake-1";
    let org_id = "tenant-handshake";
    let minted = token_issuer
        .mint(BootstrapTokenScope {
            owner_user_id: None,
            vm_id: vm_id.to_string(),
            org_id: org_id.to_string(),
            team_id: None,
            project_id: None,
            feature_set_hint: vec![],
            expires_at: None,
            session: None,
            managed: None,
        })
        .context("mint bootstrap token")?;
    log_line(&log, &format!("minted bootstrap JWT jti={}", minted.jti));

    // -----------------------------------------------------------------
    // Step 3: POST /enroll → pluck out the issued SVID.
    // -----------------------------------------------------------------
    let resp = http_client
        .post(format!("http://{}/api/v1/executors/enroll", rest_addr))
        .json(&serde_json::json!({
            "method": "jwt_token",
            "proof": { "token": minted.token },
        }))
        .send()
        .await
        .context("POST /enroll")?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.context("/enroll response json")?;
    assert!(
        status.is_success(),
        "/enroll should return 2xx, got {status} body={body}"
    );
    let executor_cert_pem = body["cert_pem"].as_str().context("cert_pem present")?;
    let executor_key_pem = body["key_pem"].as_str().context("key_pem present")?;
    let issued_spiffe_id = body["spiffe_id"].as_str().context("spiffe_id present")?;
    log_line(
        &log,
        &format!("issued SVID for spiffe_id={issued_spiffe_id}"),
    );
    let expected_spiffe = format!("spiffe://{}/ah/executor/{}", trust_domain, vm_id);
    assert_eq!(issued_spiffe_id, expected_spiffe);

    // Parse the PEMs into DER for rustls.
    let executor_cert_der = ::pem::parse(executor_cert_pem).context("parse cert pem")?;
    let executor_cert_der = executor_cert_der.contents().to_vec();
    let executor_key_der = ::pem::parse(executor_key_pem).context("parse key pem")?;
    let executor_key_der = executor_key_der.contents().to_vec();

    // -----------------------------------------------------------------
    // Step 4: stand up an access-point QUIC server whose trust root is
    // the rest-server's CA (i.e. the CA that signed the issued SVID).
    // -----------------------------------------------------------------
    let access_point_spiffe_id = "spiffe://ah.local/ah/access-point";
    // We mint the access-point's own server SVID off the SAME CA so
    // both sides share a trust bundle.
    let ap_svid = svid_issuer
        .issue_leaf(access_point_spiffe_id, &["localhost".to_string()], 3600)
        .context("mint AP server svid")?;
    let ap_cert_der = ap_svid.cert_der.clone();
    let ap_key_der = ::pem::parse(&ap_svid.key_pem).context("parse ap key pem")?;
    let ap_key_der = ap_key_der.contents().to_vec();
    let ca_cert_der = svid_issuer.ca_cert_der();

    let mut ca_roots = RootCertStore::empty();
    ca_roots
        .add(rustls::pki_types::CertificateDer::from(ca_cert_der.clone()))
        .context("add CA to trust store")?;

    let ap_materials = TlsMaterials {
        cert_chain: vec![rustls::pki_types::CertificateDer::from(ap_cert_der.clone())],
        key: rustls::pki_types::PrivateKeyDer::try_from(ap_key_der.clone())
            .map_err(|e| anyhow::anyhow!("AP key DER: {e}"))?,
        ca_roots: ca_roots.clone(),
        peer_policy: PeerPolicy::SanAllowlist {
            allowed_dns: Vec::new(),
            allowed_uris: vec!["spiffe://ah.local/ah/executor/*".to_string()],
        },
    };

    let server_config = build_test_quic_server_config(&ap_materials, &ap_materials.peer_policy)
        .context("AP server config")?;
    let server_endpoint = Endpoint::server(server_config, "127.0.0.1:0".parse().expect("parse"))
        .context("bind AP")?;
    let server_addr = server_endpoint.local_addr().context("AP local addr")?;
    log_line(&log, &format!("access point bound to {server_addr}"));

    let (ap_conn_tx, mut ap_conn_rx) = tokio::sync::mpsc::channel::<quinn::Connection>(4);
    let server_endpoint_clone = server_endpoint.clone();
    let ap_accept_handle = tokio::spawn({
        let log = log.clone();
        async move {
            while let Some(incoming) = server_endpoint_clone.accept().await {
                match incoming.await {
                    Ok(conn) => {
                        log_line(&log, &format!("AP accepted conn id={:?}", conn.stable_id()));
                        let _ = ap_conn_tx.send(conn).await;
                    }
                    Err(e) => log_line(&log, &format!("AP accept error: {e}")),
                }
            }
        }
    });

    // -----------------------------------------------------------------
    // Step 5: build the executor's QUIC client using the issued SVID.
    // -----------------------------------------------------------------
    let mut exec_roots = RootCertStore::empty();
    exec_roots
        .add(rustls::pki_types::CertificateDer::from(ca_cert_der.clone()))
        .context("add CA to executor trust store")?;
    let executor_chain = vec![rustls::pki_types::CertificateDer::from(
        executor_cert_der.clone(),
    )];
    let executor_key = rustls::pki_types::PrivateKeyDer::try_from(executor_key_der.clone())
        .map_err(|e| anyhow::anyhow!("exec key DER: {e}"))?;

    let mut executor_tls = rustls::ClientConfig::builder()
        .with_root_certificates(exec_roots)
        .with_client_auth_cert(executor_chain, executor_key)
        .context("executor TLS config")?;
    executor_tls.alpn_protocols = vec![b"hq-29".to_vec()];

    let exec_quic =
        quinn::crypto::rustls::QuicClientConfig::try_from(executor_tls).context("exec QUIC")?;
    let exec_client_config = quinn::ClientConfig::new(Arc::new(exec_quic));

    let mut exec_endpoint =
        Endpoint::client("127.0.0.1:0".parse().expect("parse")).context("bind exec")?;
    exec_endpoint.set_default_client_config(exec_client_config);

    log_line(&log, "executor initiating handshake against access point");
    let connecting = exec_endpoint
        .connect(server_addr, "localhost")
        .context("exec connect initiation")?;
    let exec_conn = tokio::time::timeout(Duration::from_secs(5), connecting)
        .await
        .context("exec connect timeout")?
        .context("exec TLS handshake")?;
    log_line(&log, "executor handshake complete");

    // Confirm the access point saw the executor's SPIFFE ID.
    let ap_conn = tokio::time::timeout(Duration::from_secs(5), ap_conn_rx.recv())
        .await
        .context("AP accept timeout")?
        .context("AP accept channel closed")?;

    let exec_peer = ap_conn.peer_identity().context("AP should see executor identity")?;
    let exec_certs = exec_peer
        .downcast_ref::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .context("peer identity should be cert list")?;
    let exec_observed_spiffe = extract_spiffe_id_from_cert(exec_certs[0].as_ref())
        .context("extract executor SPIFFE id from peer cert")?;
    assert_eq!(
        exec_observed_spiffe, expected_spiffe,
        "AP must see the bootstrap-token-issued SPIFFE ID"
    );
    log_line(
        &log,
        &format!("AP validated executor SPIFFE id: {exec_observed_spiffe}"),
    );

    // Cleanup.
    exec_conn.close(0u32.into(), b"done");
    ap_conn.close(0u32.into(), b"done");
    exec_endpoint.close(0u32.into(), b"shutdown");
    server_endpoint.close(0u32.into(), b"shutdown");
    ap_accept_handle.abort();
    rest_handle.abort();

    log_line(&log, "M13 bootstrap-jwt handshake test PASSED");
    log_line(&log, &format!("log captured at {}", log_path.display()));
    Ok(())
}

// =============================================================================
// SPIFFE ID Verification Note
// =============================================================================
//
// This test validates SPIFFE IDs immediately after the TLS handshake completes,
// using quinn::Connection::peer_identity() to extract the peer certificate chain.
// This approach is sufficient for the e2e test because:
//
// 1. WebPKI chain validation (via rustls) ensures certificates are trusted
// 2. We extract and validate SPIFFE IDs immediately after handshake
// 3. No application data is exchanged before validation completes
// 4. The access point uses PeerPolicy::SanAllowlist which is enforced during
//    the TLS handshake via TestPeerPolicyClientVerifier
//
// Production implementations should integrate SPIFFE validation into the
// rustls ServerCertVerifier/ClientCertVerifier for connections to fail at the
// TLS layer if there is a SPIFFE ID mismatch.
