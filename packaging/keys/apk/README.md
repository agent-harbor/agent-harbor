# The Alpine repository's RSA keys

This directory holds the public keys that a host trusts for the Agent Harbor
Alpine repository (`https://apk.agent-harbor.com`). Each key is one file,
named exactly as apk looks it up in `/etc/apk/keys/`: `<keyname>.rsa.pub`,
the PEM `PUBLIC KEY` of a 4096-bit RSA key. `<keyname>` is the name infra
seals as `APK_KEY_NAME`, without the `.rsa.pub` suffix.

Everything that trusts an Alpine key is built from this directory:

- the `agent-harbor-keys` package installs each file as
  `/etc/apk/keys/<keyname>.rsa.pub`;
- the repository serves each file at `keys/<keyname>.rsa.pub`;
- the install script pins the SHA-256 of each file
  (`scripts/bundle-install-script.sh`);
- the release refuses to sign with a key whose public half is not here
  (`scripts/build-alpine-repo.sh`).

`scripts/apk_keys.py` reads the directory. It refuses a file that is not
`README.md` or a `<keyname>.rsa.pub` PEM RSA public key of at least 4096
bits.

## No key yet

infra mints the production key (`release-apk-signing`) and seals its
private half (`APK_SIGNING_KEY`, the base64 of the PEM private key) and its
name (`APK_KEY_NAME`). Until the operator copies the minted public key here,
verbatim from infra `keys/<keyname>.rsa.pub`, the directory holds no key, and
so, on purpose:

- the release fails when it builds `agent-harbor-keys`, and
  `build-alpine-repo.sh` refuses to sign: the Alpine repository is never
  published unsigned;
- the install script's APK route stops before any change, because the bundle
  pins no key.

The tests sign their repositories with throwaway keys generated at test time
and bundle the install script with `--keys-dir`, so they do not need this
directory to hold a key.

See `specs/Packaging.md` § "Signed Arch and Alpine repositories" and
metacraft-dev-guidelines `policies/package-repository-keys.md` § 4.2.
