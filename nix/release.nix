# Just what the release job and the commit check need: `just release`, the
# man page that `just set-version` rebuilds, and `cog`. The release job uses
# this rather than the dev shell for the reason nix/manpage.nix gives: every
# package pulled from the binary cache is one more download that can fail and
# stop a release. Same pin as shell.nix.
let
  pkgs = import ./pinned.nix;
in
pkgs.mkShell {
  packages = with pkgs; [
    just
    pandoc
    cocogitto
  ];
}
