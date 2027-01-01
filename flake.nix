{
  description = "CLI to add nixpkgs PR patch inputs to flake.nix";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    inputs@{
      flake-parts,
      crane,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];

      perSystem =
        {
          pkgs,
          lib,
          self',
          ...
        }:
        let
          craneLib = crane.mkLib pkgs;
          src = craneLib.cleanCargoSource ./.;

          commonArgs = {
            inherit src;
            strictDeps = true;
          };

          # dependencies only, cached separately from the crate itself
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;

          nix-pr-patches = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
              nativeBuildInputs = [
                pkgs.installShellFiles
                pkgs.makeWrapper
              ];
              # the merged-check tests run a local git repo and http server,
              # and read a token from nix's configuration
              nativeCheckInputs = [
                pkgs.git
                pkgs.nix
                pkgs.cacert
              ];
              __darwinAllowLocalNetworking = true;
              postInstall = ''
                # clap_complete's registration scripts call back into the
                # binary for candidates (e.g. --pre/--post targets)
                for shell in bash zsh fish; do
                  PATH="$out/bin:$PATH" COMPLETE=$shell nix-pr-patches > nix-pr-patches.$shell
                done
                installShellCompletion --cmd nix-pr-patches \
                  --bash nix-pr-patches.bash \
                  --zsh nix-pr-patches.zsh \
                  --fish nix-pr-patches.fish
                # git is only needed for the merged-check fallback
                wrapProgram $out/bin/nix-pr-patches --suffix PATH : ${lib.makeBinPath [ pkgs.git ]}
              '';
              meta.mainProgram = "nix-pr-patches";
            }
          );
        in
        {
          packages.default = nix-pr-patches;

          checks = {
            inherit nix-pr-patches;
            clippy = craneLib.cargoClippy (
              commonArgs
              // {
                inherit cargoArtifacts;
                cargoClippyExtraArgs = "--all-targets -- --deny warnings";
              }
            );
            fmt = craneLib.cargoFmt { inherit src; };
          };

          devShells.default = craneLib.devShell {
            checks = self'.checks;
            packages = [
              pkgs.git
              pkgs.changie
            ];
          };
        };
    };
}
