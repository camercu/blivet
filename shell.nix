let
  pkgs = import ./nix/pinned.nix;
in
pkgs.mkShell {
  packages = with pkgs; [
    rustup
    just
    jq
    pre-commit
    docker-client
    cocogitto
    pandoc
    cargo-deny
    cargo-llvm-cov
    cargo-machete
    cargo-mutants
    cargo-nextest
    cargo-public-api
    cargo-semver-checks
    typos
    taplo
    markdownlint-cli2
    actionlint
    shellcheck
  ];
}
