{
  description = "Rust streaming gateway and distributable NixOS Agent bundles";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }: let
    systems = [ "x86_64-linux" "aarch64-linux" ];
    eachSystem = nixpkgs.lib.genAttrs systems;
  in {
    lib.mkAgentContainer = import ./nix/mk-agent-container.nix;
    lib.mkAgent = import ./nix/mk-agent.nix;
    packages = eachSystem (system: let
      pkgs = import nixpkgs { inherit system; };
      runtime = pkgs.rustPlatform.buildRustPackage {
        pname = "agentcluster";
        version = "0.2.0";
        src = pkgs.lib.fileset.toSource {
          root = ./.;
          fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./migrations ./tests ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.sqlite ];
        # HTTP integration tests use only loopback, including in Nix's sandbox.
        doCheck = true;
      };
    in {
      default = runtime;
      agentcluster = runtime;
      douyin-agent = self.lib.mkAgent { inherit pkgs; nixpkgsRev = nixpkgs.rev; }
        (import ./agents/douyin/agent.nix { inherit pkgs; });
    });
    devShells = eachSystem (system: let pkgs = import nixpkgs { inherit system; }; in {
      default = pkgs.mkShell {
        packages = [ pkgs.cargo pkgs.rustc pkgs.rustfmt pkgs.curl pkgs.git pkgs.python3 pkgs.sqlite ];
      };
    });
    checks = eachSystem (system: let
      pkgs = import nixpkgs { inherit system; };
      bundle = self.packages.${system}.douyin-agent;
    in {
      runtime = self.packages.${system}.agentcluster;
      bundle = pkgs.runCommand "agent-bundle-smoke" {
        nativeBuildInputs = [ pkgs.curl pkgs.jq pkgs.python3 ];
      } ''
        test -x ${bundle}/bin/curl
        test -x ${bundle}/bin/jq
        jq -e '.schemaVersion == 1 and .skills[0].name == "douyin-data"' ${bundle}/share/agentcluster/manifest.json
        jq -e '.softwareVersions.curl != "" and .softwareVersions.jq != "" and .nixpkgsRev != ""' ${bundle}/share/agentcluster/manifest.json
        printf '```agentcluster-software-versions\ncurl = %s\njq = %s\n```\n' \
          "$(jq -r '.softwareVersions.curl' ${bundle}/share/agentcluster/manifest.json)" \
          "$(jq -r '.softwareVersions.jq' ${bundle}/share/agentcluster/manifest.json)" >AGENTS.md
        python3 ${./nix/check-software-versions.py} ${bundle}/share/agentcluster/manifest.json AGENTS.md
        touch $out
      '';
    } // (import ./tests/nix/checks.nix {
      inherit pkgs;
      mkAgent = self.lib.mkAgent;
      mkAgentContainer = self.lib.mkAgentContainer;
    }));
  };
}
