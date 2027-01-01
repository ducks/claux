let
  pkgs = import (builtins.fetchTarball {
    name = "source";
    url = "https://github.com/NixOS/nixpkgs/archive/6510408d147d8c5e6d76043e899e9251756f6a75.tar.gz";
    sha256 = "sha256-XK4KceonkwD8LuMAt/vNrz982mXJM5jeHAxMwsUXXAQ=";
  }) {};
in pkgs.mkShellNoCC {
  packages = with pkgs; [ python3 zola gnumake git ];
}
