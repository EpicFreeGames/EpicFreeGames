{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: rec {
        default = epicfreegames;

        epicfreegames = pkgs.rustPlatform.buildRustPackage {
          pname = "epicfreegames";
          version = "0.1.0";
          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./build.rs
              ./assets
              ./migrations
              ./src
              ./tests
            ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [
            pkgs.tailwindcss_4
            pkgs.topcoat-cli
          ];
          doCheck = false;
          buildPhase = ''
            runHook preBuild
            topcoat asset bundle --release --bin epicfreegames --out build-assets
            runHook postBuild
          '';
          installPhase = ''
            runHook preInstall
            install -Dm755 target/release/epicfreegames "$out/bin/epicfreegames"
            cp -r build-assets "$out/bin/assets"
            runHook postInstall
          '';
        };

        site = pkgs.stdenv.mkDerivation (finalAttrs: {
          pname = "epicfreegames-site";
          version = "0.0.1";
          src = ./site;

          nativeBuildInputs = [
            pkgs.nodejs
            pkgs.pnpm
            pkgs.pnpmConfigHook
          ];

          pnpmDeps = pkgs.fetchPnpmDeps {
            inherit (finalAttrs) pname version src;
            fetcherVersion = 4;
            hash = "sha256-lBiECJQABiScx2cJuE0tWy0kY/0+eqTiLC/5h6yBvAE=";
          };

          env = {
            PUBLIC_BOT_NAME = "EpicFreeGames";
            PUBLIC_BASE_URL = "https://epicfreegames.net";
          };

          buildPhase = ''
            runHook preBuild
            pnpm build
            runHook postBuild
          '';

          installPhase = ''
            runHook preInstall
            cp -r dist $out
            runHook postInstall
          '';
        });
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.cargo
            pkgs.clippy
            pkgs.deno
            pkgs.otel-tui
            pkgs.playwright-driver.browsers
            pkgs.postgresql_18
            pkgs.rust-analyzer
            pkgs.rustc
            pkgs.rustfmt
            pkgs.tailwindcss_4
            pkgs.topcoat-cli
          ];
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";

          shellHook = ''
            export PLAYWRIGHT_BROWSERS_PATH="${pkgs.playwright-driver.browsers}"
            for chromium in \
              "${pkgs.playwright-driver.browsers}"/chromium-*/chrome-linux64/chrome \
              "${pkgs.playwright-driver.browsers}"/chromium-*/chrome-linux/chrome \
              "${pkgs.playwright-driver.browsers}"/chromium-*/chrome-mac*/Chromium.app/Contents/MacOS/Chromium; do
              if [ -x "$chromium" ]; then
                export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$chromium"
                break
              fi
            done
          '';
        };
      });

      nixosModules.default =
        { pkgs, ... }@args:
        let
          epicfreegamesPkg = self.packages.${pkgs.stdenv.hostPlatform.system}.epicfreegames;
          sitePkg = self.packages.${pkgs.stdenv.hostPlatform.system}.site;
        in
        import ./module.nix { inherit epicfreegamesPkg sitePkg; } args;
    };
}
