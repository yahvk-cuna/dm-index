{
  description = "Token-efficient DreamMaker codebase indexer and symbol slicer";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    {
      self,
      nixpkgs,
    }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      eachSystem = nixpkgs.lib.genAttrs supportedSystems;
      pkgsFor = eachSystem (system: import nixpkgs { inherit system; });
      manifest = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    in
    {
      packages = eachSystem (
        system:
        let
          pkgs = pkgsFor.${system};
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = manifest.package.name;
            version = manifest.package.version;
            src = pkgs.lib.cleanSource ./.;

            # nixpkgs cargoSetupHook (cargoUseSystemLibs) automatically exports
            # LIBSQLITE3_SYS_USE_PKG_CONFIG=1, overriding rusqlite's `bundled` feature.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.sqlite ];
            nativeCheckInputs = [ pkgs.git ];

            cargoLock = {
              lockFile = ./Cargo.lock;
              outputHashes = {
                "dreammaker-0.1.0" = "sha256-3N/nlu4Is3kvb3/Dr5MfTAvJmUIWmaiWnHlime3P4L8=";
              };
            };

            meta = with pkgs.lib; {
              description = "Token-efficient DreamMaker codebase indexer and symbol slicer";
              license = licenses.gpl3Only;
              mainProgram = "dm-index";
            };
          };
        }
      );

      devShells = eachSystem (
        system:
        let
          pkgs = pkgsFor.${system};
        in
        {
          default = pkgs.mkShell {
            packages = [
              pkgs.rustc
              pkgs.cargo
              pkgs.clippy
              pkgs.rustfmt
            ];
          };
        }
      );
    };
}
