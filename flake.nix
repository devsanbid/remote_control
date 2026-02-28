{
  description = "wlrd - Wayland Remote Display";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
  };

  outputs = { self, nixpkgs, rust-overlay, ... }:
  let
    system = "x86_64-linux";
    pkgs = import nixpkgs {
      inherit system;
      overlays = [ rust-overlay.overlays.default ];
    };

    rustToolchain = pkgs.rust-bin.stable.latest.default.override {
      extensions = [ "rust-src" "rust-analyzer" ];
    };
  in {
    devShells.${system}.default = pkgs.mkShell {
      name = "wlrd-dev";

      nativeBuildInputs = with pkgs; [
        rustToolchain
        pkg-config
        clang
      ];

      buildInputs = with pkgs; [
        # Wayland
        wayland
        wayland-protocols
        libxkbcommon

        # PipeWire (for screen capture)
        pipewire
        pipewire.dev

        # Video encoding (for future FFmpeg integration)
        ffmpeg_7
        libva

        # Graphics
        libdrm
        mesa
        vulkan-loader
        vulkan-headers

        # TLS
        openssl

        # Input injection (enigo requires libxdo on X11)
        xdotool
      ];

      LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";

      shellHook = ''
        export PKG_CONFIG_PATH="${pkgs.pipewire.dev}/lib/pkgconfig:$PKG_CONFIG_PATH"
        echo "wlrd development shell"
        echo "Rust: $(rustc --version)"
        echo "Cargo: $(cargo --version)"
      '';
    };
  };
}
