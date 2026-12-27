{
  description = "NixOS container runtime and workspace node agent for Agentcluster";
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
          fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./migrations ./tests ./nix ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.sqlite ];
        # HTTP integration tests use only loopback, including in Nix's sandbox.
        doCheck = true;
        meta = with pkgs.lib; {
          description = "NixOS container runtime and workspace node agent for Agentcluster";
          homepage = "https://github.com/prophetttt/agentcluster";
          license = licenses.asl20;
          mainProgram = "agentcluster";
          platforms = systems;
        };
      };
    in {
      default = runtime;
      agentcluster = runtime;
    });
    formatter = eachSystem (system: (import nixpkgs { inherit system; }).nixfmt-rfc-style);
    devShells = eachSystem (system: let pkgs = import nixpkgs { inherit system; }; in rec {
      default = pkgs.mkShell {
        packages = [ pkgs.cargo pkgs.rustc pkgs.rustfmt pkgs.curl pkgs.git pkgs.python3 pkgs.sqlite ];
      };
      tests = pkgs.mkShell {
        inputsFrom = [ default ];
        packages = [ pkgs.clippy pkgs.codex pkgs.bubblewrap pkgs.jq pkgs.iproute2 ];
      };
    });
    checks = eachSystem (system: let
      pkgs = import nixpkgs { inherit system; };
    in {
      runtime = self.packages.${system}.agentcluster;
    } // (import ./tests/nix/checks.nix {
      inherit pkgs nixpkgs system;
      mkAgent = self.lib.mkAgent;
      mkAgentContainer = self.lib.mkAgentContainer;
    }));
  };
}
