# Homebrew formula template for the osm-tile-compiler command line, from the
# release archives. scripts/fill-packaging.py fills in the version and the
# SHA-256 of each archive; publish the filled copy to a tap.
class OsmTileCompiler < Formula
  desc "Compile OpenStreetMap extracts into OpenMapTiles basemaps (PMTiles, MBTiles)"
  homepage "https://github.com/Limina-Agency/osm-tile-compiler"
  version "@VERSION@"
  license "Apache-2.0"

  base = "https://github.com/Limina-Agency/osm-tile-compiler/releases/download/v#{version}"

  on_macos do
    on_arm do
      url "#{base}/osm-tile-compiler-#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "@SHA256_AARCH64_APPLE_DARWIN@"
    end
    on_intel do
      url "#{base}/osm-tile-compiler-#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "@SHA256_X86_64_APPLE_DARWIN@"
    end
  end

  on_linux do
    on_arm do
      url "#{base}/osm-tile-compiler-#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "@SHA256_AARCH64_UNKNOWN_LINUX_GNU@"
    end
    on_intel do
      url "#{base}/osm-tile-compiler-#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "@SHA256_X86_64_UNKNOWN_LINUX_GNU@"
    end
  end

  def install
    bin.install "osm-tile-compiler"
    doc.install "README.md", "NOTICE", "THIRD-PARTY-LICENSES", "third-party"
    generate_completions_from_executable(bin/"osm-tile-compiler", "completions")
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/osm-tile-compiler --version")
    capabilities = JSON.parse(shell_output("#{bin}/osm-tile-compiler capabilities --json"))
    assert_includes capabilities["jobKinds"], "compile_basemap"
  end
end
