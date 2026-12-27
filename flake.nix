{
  description = "vic3-tiger: validator for Victoria 3 mods";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      version = (lib.importTOML ./Cargo.toml).package.version;

      mkTiger =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
          pname = "vic3-tiger";
          inherit version;

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./build.rs
              ./src
              ./benches
              ./tiger-lsp
              ./tiger-tables
              ./utils
              ./vic3-tiger
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          # tikv-jemalloc-sys: link the nixpkgs jemalloc (built with the `_rjem_` prefix it expects)
          # instead of building the vendored copy. Newer nixpkgs require this: the cargo setup hook
          # points JEMALLOC_OVERRIDE at a nonexistent path unless a package provides it.
          buildInputs = lib.optionals (!pkgs.stdenv.hostPlatform.isWindows) [
            pkgs.rust-jemalloc-sys
          ];

          cargoBuildFlags = [
            "-p"
            "vic3-tiger"
            "-p"
            "tiger-lsp"
          ];
          cargoTestFlags = [
            "-p"
            "vic3-tiger"
            "-p"
            "tiger-lsp"
          ];

          meta = {
            description = "Validator that checks Victoria 3 mod files for mistakes and warns about them";
            homepage = "https://github.com/amtep/tiger";
            license = lib.licenses.gpl3Plus;
            mainProgram = "vic3-tiger";
          };
        };
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          vic3-tiger = mkTiger pkgs;
        in
        {
          inherit vic3-tiger;
          default = vic3-tiger;
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.cargo
            pkgs.rustc
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
          ];
          env.RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });

      homeManagerModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.programs.vic3-tiger;
        in
        {
          options.programs.vic3-tiger = {
            enable = lib.mkEnableOption "vic3-tiger, a validator for Victoria 3 mods";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.vic3-tiger;
              defaultText = lib.literalExpression "vic3-tiger.packages.\${pkgs.stdenv.hostPlatform.system}.vic3-tiger";
              description = "The vic3-tiger package to install.";
            };
          };

          config = lib.mkIf cfg.enable { home.packages = [ cfg.package ]; };
        };

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
