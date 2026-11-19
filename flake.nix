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
              ./tiger-tables
              ./utils
              ./vic3-tiger
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          cargoBuildFlags = [
            "-p"
            "vic3-tiger"
          ];
          cargoTestFlags = [
            "-p"
            "vic3-tiger"
          ];

          # self_update links against openssl
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.openssl ];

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
            pkgs.pkg-config
            pkgs.openssl
          ];
          env.RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
