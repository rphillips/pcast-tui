# SPDX-License-Identifier: Apache-2.0
{
  description = "pcast-tui development environment";

  inputs = {
    flake-utils.url = "github:numtide/flake-utils";
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = {
    flake-utils,
    nixpkgs,
    treefmt-nix,
    rust-overlay,
    ...
  }:
    flake-utils.lib.eachSystem ["x86_64-linux" "aarch64-linux"] (
      system: let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [(import rust-overlay)];
        };
        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        treefmtEval = treefmt-nix.lib.evalModule pkgs {
          projectRootFile = "flake.nix";
          programs.nixfmt.enable = true;
        };
      in {
        devShells.default = pkgs.mkShell {
          packages =
            [
              rustToolchain
            ]
            ++ (with pkgs; [
              zstd
              openssl
              pkg-config
              sqlite
              protobuf
              crun
              bats
              xz
              bzip2
              git
              bc
            ]);
        };

        formatter = treefmtEval.config.build.wrapper;
      }
    );
}
