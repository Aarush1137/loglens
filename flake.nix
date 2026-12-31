{
  description = "Analyse huge log files fast — streaming, parallel, TUI";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }: let
    systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
    forAll = nixpkgs.lib.genAttrs systems;
  in {
    packages = forAll (system: let pkgs = nixpkgs.legacyPackages.${system}; in {
      default = pkgs.rustPlatform.buildRustPackage {
        pname = "loglens"; version = "0.3.0"; src = self;
        cargoLock.lockFile = ./Cargo.lock;
        meta = with pkgs.lib; { description = "Analyse huge log files fast — streaming, parallel, TUI"; license = licenses.mit; mainProgram = "loglens"; };
      };
    });
  };
}
