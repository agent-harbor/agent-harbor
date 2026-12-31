#!/bin/sh
# facet-bridge v1 revision 5: runs a pre-facet hook body kept beside the facets,
# after re-checking at run time that it is a LISTED body (by sha256 of its canonical form)
# facet-config: -
d=${0%/*}; name=${0##*/}; owner=${name#??-}; event=${d##*/}; event=${event%.d}
v0=${d%/*}/$event.$owner-v0
case $event in post-*) blocking=0 ;; *) blocking=1 ;; esac
bad() {
  echo "facet-bridge: $event: $v0 $1; refusing it" >&2
  [ "$blocking" = 1 ] && exit 1
  exit 0
}
[ -f "$v0" ] && [ ! -L "$v0" ] || bad "is missing or not a regular file"
if command -v sha256sum >/dev/null 2>&1; then hash() { sha256sum; }
elif command -v shasum >/dev/null 2>&1; then hash() { shasum -a 256; }
else bad "cannot be checked: no sha256sum or shasum on PATH"; fi
# The canonical form: per-install variable lines replaced by fixed placeholders, each value
# checked against its strict form first (a line that has the key but not the form is refused).
canon() {
  while IFS= read -r line || [ -n "$line" ]; do
    case $line in
    PREK=*)
      v=${line#PREK=}; v=${v#\"}; v=${v%\"}
      case $v in /*) ;; *) return 1 ;; esac
      case $v in *[!A-Za-z0-9._/+-]*) return 1 ;; esac
      printf '%s\n' 'PREK=<prek>' ;;
    INSTALL_PYTHON=*)
      v=${line#INSTALL_PYTHON=}; v=${v#\'}; v=${v%\'}
      case $v in /*) ;; *) return 1 ;; esac
      case $v in *[!A-Za-z0-9._/+-]*) return 1 ;; esac
      printf '%s\n' 'INSTALL_PYTHON=<python>' ;;
    *) printf '%s\n' "$line" ;;
    esac
  done <"$v0"
}
c=$(canon) || bad "carries a per-install line that is not in its strict form"
h=$(printf '%s\n' "$c" | hash) || bad "cannot be hashed"
h=${h%% *}
case $owner:$h in
# Reprobuild v0 dispatchers, one set per release that generated them (filled from each release's
# generator before acceptance): reprobuild 0.2.38
reprobuild:ed360d15c9a853d02e8f342facd1a24f33dd5426d11be98bbd353f877ecd4170|\
reprobuild:bfa8b71275b79247f8719064cfd49b509345854bac754a03ea884e0682a2db5f|\
reprobuild:b533792f953bb397568a4b4ea5e20ebf397f45d8b0a898cc075db2b85559e22e|\
reprobuild:79d322dcf1f6f06fc4d6fba69e33af3594749ae29a6050ccb01436ccb3143dfb|\
reprobuild:feec42082069191dc2eb2740d5708f1c44cf3d7170b48de9f5fbc0d8eca7a3ce) ;;
# reprobuild agents f1c24c41 (pre-release; moves under the first release that carries it)
reprobuild:f14a7f3f0004bf61bc579635d6dee7e5987b98ca57262486a2bd63663ea460b5|\
reprobuild:eb95a671754ba98aa4e25d146ac133be70744107e8f56531361a2bfe3a4c3ebf|\
reprobuild:c08363f77b9dffbb4ae3d6769ee85000f892e45e73fdc0964fc6d54f0e71c32a|\
reprobuild:67fb1e022e8430b622d80b81d4245c2d3df92d038c89cb813da83e1594f30ffe|\
reprobuild:48c4f6a24f72ef0928720f8047e54ef23b6feaf793e520620db1efb8fdeabd05) ;;
# Agent Harbor's wrapper, written by its installer before facets with prek 0.3.11:
# pre-commit and pre-push, 5024f17908 to 7ae1bf8e35; pre-commit and pre-push, e8b388d709 to 65a498af51
agent-harbor:9860d65c45153bb26b051fa00b43590c26f560d7675640040cc811f5a4c72c59|\
agent-harbor:e6e5d19ef5a752de2c64644d6504e85bf390f53e8f09b989a88cfbf3f6c0bffb|\
agent-harbor:0b61ae531348d16bc1eb0a9edb3358c23091405908432a924e28a9625f483351|\
agent-harbor:0658f44d587bfe03f86a66257b47ef3c759348d74929ca9fc2bd6b9cf92a4259) ;;
# prek and pre-commit shims: their canonical-form shas are added by amending this list (none yet)
*) bad "is not a listed $owner body (canonical sha256 $h)" ;;
esac
exec /bin/sh "$v0" "$@"
