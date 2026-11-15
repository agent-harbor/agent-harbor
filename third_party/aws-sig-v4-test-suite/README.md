# AWS Signature Version 4 test suite (vendored)

The `v4/` directory is a verbatim copy of AWS's published Signature Version 4
known-answer test suite, as shipped in the `tests/aws-signing-test-suite/v4/`
directory of [awslabs/aws-c-auth](https://github.com/awslabs/aws-c-auth) at
commit `5bc032df1a2370ddc98be28df0220d6073182212`. It is the same suite AWS
documents in the SigV4 developer guide ("Signature Version 4 test suite") and
that botocore and the other AWS SDKs test their signers against.

Licence: Apache-2.0, copyright Amazon.com, Inc. or its affiliates. The licence
text is in `LICENSE` and the upstream notice in `NOTICE`, both copied
unchanged. The files are test data only: no code is copied from aws-c-auth,
and nothing outside the tests reads them.

Each vector directory holds `context.json` (credentials, region, service,
timestamp and signing options), `request.txt` (the request to sign) and, for
both header-based and query-based (presigned) signing, the expected canonical
request, string to sign, signature and signed request.

`crates/ah-cloud-vm/tests/sigv4_test_suite.rs`
(`test_sigv4_known_answer_vectors_with_session_token`) runs every vector in
both modes against the AWS adapter's signer
(`crates/ah-cloud-vm/src/sigv4.rs`).

To refresh, copy `tests/aws-signing-test-suite/v4/` from a newer aws-c-auth
commit over `v4/`, update the commit above, and run that test.
