{
  description = "CLI to add nixpkgs PR patch inputs to flake.nix";

  inputs = {
    nixpkgs.follows = "lean4-nix/nixpkgs";
    flake-parts.url = "github:hercules-ci/flake-parts";
    lean4-nix.url = "github:lenianiva/lean4-nix";
  };

  outputs =
    inputs@{
      nixpkgs,
      flake-parts,
      lean4-nix,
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
          system,
          pkgs,
          ...
        }:
        let
          lake2nix = pkgs.callPackage lean4-nix.lake { };
        in
        {
          _module.args.pkgs = import nixpkgs {
            inherit system;
            overlays = [ (lean4-nix.readToolchainFile ./lean-toolchain) ];
          };

          # mkPackage sets nativeBuildInputs itself, so the completions are
          # added on the finished derivation
          packages.default =
            (lake2nix.mkPackage {
              name = "nix-pr-patches";
              src = ./.;
              propagatedBuildInputs = [
                pkgs.curl
                pkgs.git
              ];
              installArtifacts = false;
            }).overrideAttrs
              (old: {
                nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.installShellFiles ];
                postInstall = (old.postInstall or "") + ''
                  installShellCompletion --cmd nix-pr-patches \
                    --bash completions/nix-pr-patches.bash \
                    --zsh completions/_nix-pr-patches \
                    --fish completions/nix-pr-patches.fish
                '';
              });

          devShells.default = pkgs.mkShell {
            packages = with pkgs.lean; [ lean-all ];
          };
        };
    };
}
