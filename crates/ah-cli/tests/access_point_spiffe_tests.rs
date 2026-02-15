// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use ah_connectivity::install_default_crypto_provider;
use ah_identity_provider::{
    IdentityProvider, PeerPolicy, TlsMaterials,
    spiffe_provider::{SpiffeIdentityProvider, set_workload_api_client_factory_for_tests},
};
use anyhow::{Context, Result};
use hyper_util::rt::TokioIo;
use quinn::{ConnectionError, Endpoint};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::WebPkiClientVerifier;
use rustls::{DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::DistinguishedName as RustlsDistinguishedName;
use spiffe::transport::{Endpoint as SpiffeEndpoint, TransportError};
use spiffe::workload_api::client::WorkloadApiClient;
use spiffe::workload_api::error::WorkloadApiError;
use std::fs::File;
use std::io::{self, Write};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::io::duplex;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio::sync::oneshot;
use tempfile::Builder;
use tonic::transport::Server;
use tonic::transport::server::Connected;
use tower::service_fn;
use x509_parser::prelude::*;

type SharedLog = Arc<Mutex<File>>;

fn create_log_file(prefix: &str) -> Result<(SharedLog, PathBuf, File)> {
    let temp_file = Builder::new().prefix(prefix).tempfile().context("create log file")?;
    let (file, path) = temp_file
        .keep()
        .map_err(|e| anyhow::anyhow!("persist log file: {e}"))?;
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
                    let stream =
                        stream.lock().expect("lock connector stream").take().ok_or_else(|| {
                            io::Error::new(io::ErrorKind::Other, "client stream consumed")
                        })?;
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

/// Integration test covering specs/Public/Executor-Enrollment.status.org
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
        san.value.general_names.iter().any(
            |name| matches!(name, GeneralName::URI(uri) if uri.to_string() == server_spiffe_id)
        ),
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
    let server_config =
        build_test_quic_server_config(materials, peer_policy).expect("construct server QUIC config");
    let server_endpoint = Endpoint::server(
        server_config,
        "127.0.0.1:0".parse().expect("parse server addr"),
    )
    .expect("bind QUIC server endpoint");
    let server_addr = server_endpoint.local_addr().expect("read server addr");

    let server_handle = {
        let endpoint = server_endpoint.clone();
        tokio::spawn(async move {
            if let Some(connecting) = endpoint.accept().await {
                let _ = connecting.await;
            }
        })
    };

    let mut client_roots = RootCertStore::empty();
    client_roots
        .add(ca.cert.der().clone())
        .expect("add CA to client roots");

    let client_cert_chain = vec![CertificateDer::from(client_cert_der)];
    let client_key = PrivateKeyDer::try_from(client_key_der).expect("client key DER");
    let client_tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(client_roots)
        .with_client_auth_cert(client_cert_chain, client_key)
        .expect("build client TLS config");
    let client_quic_config =
        quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
            .expect("build client QUIC config");
    let client_config = quinn::ClientConfig::new(Arc::new(client_quic_config));

    let mut client_endpoint =
        Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
            .expect("bind QUIC client endpoint");
    client_endpoint.set_default_client_config(client_config);

    let result = client_endpoint
        .connect(server_addr, "localhost")
        .expect("build QUIC connection")
        .await;

    client_endpoint.close(0u32.into(), b"shutdown");
    server_endpoint.close(0u32.into(), b"shutdown");
    let _ = server_handle.await;

    result.map(|_| ())
}

/// Integration test covering specs/Public/Executor-Enrollment.status.org
/// `test_access_point_validates_executor_spiffe_id`.
#[tokio::test(flavor = "multi_thread")]
async fn test_access_point_validates_executor_spiffe_id() -> Result<()> {
    install_default_crypto_provider();

    let (log, log_path, _log_file) =
        create_log_file("access_point_executor_spiffe_validation")?;
    log_line(&log, "starting executor SPIFFE allowlist validation matrix");

    if let Err(err) = UdpSocket::bind("127.0.0.1:0") {
        if err.kind() == io::ErrorKind::PermissionDenied {
            log_line(
                &log,
                &format!("skipping test: UDP bind not permitted in this environment: {err}"),
            );
            eprintln!(
                "Skipping test_access_point_validates_executor_spiffe_id: UDP bind not permitted ({err})"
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
        issue_spiffe_leaf(&ca, server_spiffe_id, &["localhost"], false)
            .expect("issue server SVID");

    let (allowed_cert_der, allowed_key_der) =
        issue_spiffe_leaf(&ca, &allowed_executor_id, &[], true)
            .expect("issue allowed executor SVID");
    let (wrong_org_cert_der, wrong_org_key_der) =
        issue_spiffe_leaf(&ca, wrong_org_id, &[], true)
            .expect("issue wrong-org executor SVID");
    let (wrong_path_cert_der, wrong_path_key_der) =
        issue_spiffe_leaf(&ca, wrong_path_id, &[], true)
            .expect("issue wrong-path executor SVID");

    let mut ca_roots = RootCertStore::empty();
    ca_roots
        .add(ca.cert.der().clone())
        .context("add CA to server trust store")?;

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
    client_roots
        .add(ca.cert.der().clone())
        .expect("add CA to client roots");

    let client_cert_chain = vec![CertificateDer::from(client_cert_der)];
    let client_key = PrivateKeyDer::try_from(client_key_der).expect("client key DER");
    let mut client_tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(client_roots)
        .with_client_auth_cert(client_cert_chain, client_key)
        .expect("build client TLS config");
    // Set ALPN to match server's protocol
    client_tls_config.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_quic_config =
        quinn::crypto::rustls::QuicClientConfig::try_from(client_tls_config)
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

/// Integration test covering specs/Public/Executor-Enrollment.status.org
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
            eprintln!(
                "Skipping test_access_point_server_cert_rotation: UDP bind not permitted ({err})"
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
    log_line(&log, &format!("initial server cert serial: {initial_serial}"));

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
    let initial_server_config = build_test_quic_server_config(&initial_materials, &PeerPolicy::WebPki)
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
                        log_line(&log, &format!("server accepted connection: {:?}", conn.stable_id()));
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
    let client_config = build_test_quic_client_config(&ca, client_cert_der.clone(), client_key_der.clone());
    let mut client_endpoint =
        Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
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
    log_line(&log, &format!("rotated server cert serial: {rotated_serial}"));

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
    let rotated_server_config = build_test_quic_server_config(&rotated_materials, &PeerPolicy::WebPki)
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
    send_stream
        .finish()
        .context("finish conn1 stream after rotation")?;
    log_line(&log, "conn1 stream write succeeded after rotation (no disruption)");

    // Establish a new connection (after rotation).
    log_line(&log, "establishing new connection (after rotation)");

    // Create a fresh client config to ensure we get a new TLS session.
    let client_config2 = build_test_quic_client_config(&ca, client_cert_der.clone(), client_key_der.clone());
    let mut client_endpoint2 =
        Endpoint::client("127.0.0.1:0".parse().expect("parse client addr"))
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
    println!("Test log: {}", log_path.display());
    Ok(())
}
