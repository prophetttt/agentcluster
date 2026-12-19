{
  description = "NixOS agent containers with an LLM streaming gateway";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }: let
    systems = [ "x86_64-linux" "aarch64-linux" ];
    eachSystem = nixpkgs.lib.genAttrs systems;
  in {
    packages = eachSystem (system: let pkgs = import nixpkgs { inherit system; }; in {
      default = pkgs.writeShellApplication {
        name = "agentcluster";
        runtimeInputs = [ pkgs.python3 ];
        text = ''exec python3 ${./agentcluster/server.py} "$@"'';
      };
    });
    devShells = eachSystem (system: let pkgs = import nixpkgs { inherit system; }; in {
      default = pkgs.mkShell { packages = [ pkgs.python3 pkgs.curl ]; };
    });
    checks = eachSystem (system: let pkgs = import nixpkgs { inherit system; }; in {
      integration = pkgs.runCommand "agentcluster-tests" { nativeBuildInputs = [ pkgs.python3 ]; } ''
        cp -r ${self} source
        chmod -R u+w source
        cd source
        python3 -m unittest discover -s tests -v
        touch $out
      '';
    });
    nixosModules.default = import ./nix/module.nix self;
  };
}
