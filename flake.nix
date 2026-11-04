{
  description = "Validators for Paradox game mods: ck3-tiger, vic3-tiger, imperator-tiger, eu5-tiger and hoi4-tiger";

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

      # The binaries each enable a different game feature on tiger-lib, so they are built
      # one at a time with `-p`, the same way CI does. Building the whole workspace at once
      # would let cargo unify the features.
      tigers = [
        "ck3-tiger"
        "vic3-tiger"
        "imperator-tiger"
        "eu5-tiger"
        "hoi4-tiger"
      ];

      mkTiger =
        pkgs: pname:
        pkgs.rustPlatform.buildRustPackage {
          inherit pname version;

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./build.rs
              ./src
              ./benches
              ./tests
              ./tiger-tables
              ./tiger-bin-shared
              ./utils
              ./ck3-tiger
              ./vic3-tiger
              ./imperator-tiger
              ./eu5-tiger
              ./hoi4-tiger
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          cargoBuildFlags = [
            "-p"
            pname
          ];
          cargoTestFlags = [
            "-p"
            pname
          ];

          # self_update links against openssl
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.openssl ];

          meta = {
            description = "Validator that checks mod files for mistakes and warns about them";
            homepage = "https://github.com/amtep/tiger";
            license = lib.licenses.gpl3Plus;
            mainProgram = pname;
          };
        };
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          tigerPackages = lib.genAttrs tigers (mkTiger pkgs);
        in
        tigerPackages
        // {
          default = pkgs.symlinkJoin {
            name = "tiger-${version}";
            paths = builtins.attrValues tigerPackages;
            meta = {
              description = "All tiger mod validators";
              license = lib.licenses.gpl3Plus;
            };
          };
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
            pkgs.pkg-config
            pkgs.openssl
          ];
          env.RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
