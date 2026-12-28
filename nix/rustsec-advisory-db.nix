# The pinned RustSec advisory database (flake input `rustsec-advisory-db`) in
# the layout `cargo deny check --disable-fetch` opens: a git repository named
# after the database URL under `db-path`. With no FETCH_HEAD (whose store
# mtime would date it 1970), cargo-deny dates the snapshot by its HEAD commit,
# which carries the input's lastModified time. Built offline from the input's
# source; the commit's identity and dates are fixed, so the same input gives
# the same tree. Git reads it as another user's repository:
# scripts/check-cargo-deny.sh names it in safe.directory. specs/Dependency-Advisories.md
# (DAD-AREQ6); `just bump-advisory-db` moves the pin.
{ pkgs, src }:
let
  d = src.lastModifiedDate; # YYYYMMDDHHMMSS
  date = "${builtins.substring 0 4 d}-${builtins.substring 4 2 d}-${builtins.substring 6 2 d}";
  time = "${date}T${builtins.substring 8 2 d}:${builtins.substring 10 2 d}:${builtins.substring 12 2 d}Z";
in
pkgs.runCommand "rustsec-advisory-db-${src.shortRev}"
  {
    nativeBuildInputs = [ pkgs.git ];
    passthru = {
      inherit date;
      inherit (src) rev;
    };
  }
  ''
    # cargo-deny names the directory after the URL in deny.toml's `db-urls`.
    repo=$out/advisory-db-3157b0e258782691
    mkdir -p "$repo"
    cp -r ${src}/. "$repo"/
    chmod -R u+w "$repo"
    cd "$repo"
    export HOME=$TMPDIR GIT_AUTHOR_DATE=${time} GIT_COMMITTER_DATE=${time}
    git init -q -b main
    git add -A
    git -c user.name=advisory-db -c user.email=advisory-db@localhost commit -q -m "advisory-db ${src.rev}"
    # Only what the commit needs: the index and the sample hooks hold
    # nothing cargo-deny reads.
    rm -rf .git/index .git/hooks .git/logs
  ''
