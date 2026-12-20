{
  description = "Rust streaming gateway and distributable NixOS Agent bundles";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }: let
    systems = [ "x86_64-linux" "aarch64-linux" ];
    eachSystem = nixpkgs.lib.genAttrs systems;
  in {
    lib.mkAgent = import ./nix/mk-agent.nix;
    packages = eachSystem (system: let
      pkgs = import nixpkgs { inherit system; };
      runtime = pkgs.rustPlatform.buildRustPackage {
        pname = "agentcluster";
        version = "0.2.0";
        src = pkgs.lib.fileset.toSource {
          root = ./.;
          fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./tests ./index.html ./projects.html ./dashboard.css ./dashboard.js ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        # HTTP integration tests use only loopback, including in Nix's sandbox.
        doCheck = true;
      };
    in {
      default = runtime;
      agentcluster = runtime;
      douyin-agent = self.lib.mkAgent { inherit pkgs runtime; nixpkgsRev = nixpkgs.rev; }
        (import ./agents/douyin/agent.nix { inherit pkgs; });
    });
    devShells = eachSystem (system: let pkgs = import nixpkgs { inherit system; }; in {
      default = pkgs.mkShell {
        packages = [ pkgs.cargo pkgs.rustc pkgs.rustfmt pkgs.curl pkgs.git pkgs.python3 ];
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
        ${bundle}/bin/douyin-agent --port 18081 >worker.log 2>&1 &
        worker_pid=$!
        trap 'kill "$worker_pid"; wait "$worker_pid" || true' EXIT
        for attempt in $(seq 1 100); do
          if curl --noproxy '*' -fsS http://127.0.0.1:18081/healthz >health.json; then break; fi
          sleep 0.1
        done
        jq -e '.profile.name == "douyin-agent" and .role == "worker"' health.json
        curl --noproxy '*' -fsS http://127.0.0.1:18081/v1/chat/completions \
          -H 'Content-Type: application/json' -d '{"messages":[],"stream":true}' >response.txt
        grep -q 'data: \[DONE\]' response.txt
        touch $out
      '';
    });
    nixosModules.default = import ./nix/module.nix self;
  };
}
