{
  description = "Token-efficient DreamMaker codebase indexer and symbol slicer";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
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
      mkCrane =
        system:
        let
          pkgs = pkgsFor.${system};
          craneLib = crane.mkLib pkgs;
          src = craneLib.cleanCargoSource ./.;

          commonArgs = {
            inherit src;
            strictDeps = true;

            LIBSQLITE3_SYS_USE_PKG_CONFIG = "1";
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.sqlite ];
            nativeCheckInputs = [ pkgs.git ];

            cargoVendorDir = craneLib.vendorCargoDeps {
              inherit src;
              outputHashes = {
                "git+https://github.com/SpaceManiac/SpacemanDMM.git?rev=2ddfa3c22181b4b5d7d436beab228216be5ad7e7#2ddfa3c22181b4b5d7d436beab228216be5ad7e7" =
                  "sha256-3N/nlu4Is3kvb3/Dr5MfTAvJmUIWmaiWnHlime3P4L8=";
              };
              # SpacemanDMM's unused workspace member `crates/interval-tree` declares
              # `license-file = "LICENSE"` without providing the file, which breaks
              # `cargo package -l` during crane's git vendoring.
              overrideVendorGitCheckout =
                ps: drv:
                if builtins.any (p: p.name == "dreammaker") ps then
                  drv.overrideAttrs (old: {
                    preInstall = (old.preInstall or "") + ''
                      touch crates/interval-tree/LICENSE
                    '';
                  })
                else
                  drv;
            };

            meta = with pkgs.lib; {
              description = "Token-efficient DreamMaker codebase indexer and symbol slicer";
              license = licenses.gpl3Plus;
              mainProgram = "dm-index";
            };
          };

          cargoArtifacts = craneLib.buildDepsOnly commonArgs;

          dm-index = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
            }
          );
        in
        {
          inherit
            pkgs
            craneLib
            commonArgs
            cargoArtifacts
            dm-index
            ;
        };
    in
    {
      checks = eachSystem (
        system:
        let
          c = mkCrane system;
        in
        {
          inherit (c) dm-index;

          dm-index-clippy = c.craneLib.cargoClippy (
            c.commonArgs
            // {
              inherit (c) cargoArtifacts;
              cargoClippyExtraArgs = "--all-targets -- --deny warnings";
            }
          );

          dm-index-fmt = c.craneLib.cargoFmt {
            inherit (c.commonArgs) src;
          };
        }
      );

      packages = eachSystem (system: {
        default = (mkCrane system).dm-index;
      });

      devShells = eachSystem (
        system:
        let
          c = mkCrane system;
        in
        {
          default = c.craneLib.devShell {
            checks = self.checks.${system};
          };
        }
      );
    };
}
