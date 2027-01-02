{ pkgs ? import (builtins.fetchTarball {
    name = "source";
    url = "https://github.com/NixOS/nixpkgs/archive/6510408d147d8c5e6d76043e899e9251756f6a75.tar.gz";
    sha256 = "sha256-XK4KceonkwD8LuMAt/vNrz982mXJM5jeHAxMwsUXXAQ=";
  }) {} }:

pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    cargo rustc rustfmt clippy rust-analyzer pkg-config git gnumake python3
  ];
  buildInputs = [ pkgs.openssl ];
  RUST_BACKTRACE = 1;
}
