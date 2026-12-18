# A stand-in Alpine repository key

`agent-harbor-test-fixture@test.invalid-00000000.rsa.pub` is the public half
of a 4096-bit RSA key whose private half was discarded when it was generated.
The nFPM package tests (`tests/lib/nfpm_packages.py`) build
`agent-harbor-keys` from this directory, because `packaging/keys/apk/` holds
no key until the production key is minted. Nothing can be signed with it, so
no repository or package verifies against it. Tests that sign generate their
own throwaway keys at test time.
