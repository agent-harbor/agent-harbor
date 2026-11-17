# NSP9 server leaf certificate fixture

<!-- cspell:words newkey pkeyopt paramgen keyout addext outform -->

A self-signed P-256 certificate and its private key, used only by
`crates/ah-cli/tests/nsp9_cloud_callbacks.rs` to stand in for the
certificate the daemon's fleet listener serves. The key protects nothing:
it exists so a local TLS server can present the certificate to the
in-guest pin check.

`leaf-sha256.txt` is the expected server TLS pin, the SHA-256 of the
certificate's DER encoding, computed independently of the code under test
when the fixture was made:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout key.pem -out cert.pem -days 36500 -subj /CN=nsp9-fixture.ah.test \
  -addext subjectAltName=DNS:nsp9-fixture.ah.test
openssl x509 -in cert.pem -outform der | sha256sum | cut -d' ' -f1 > leaf-sha256.txt
```
