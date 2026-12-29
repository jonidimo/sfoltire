# Homebrew formula template for sfoltire (macOS Apple Silicon & source builds).
#
# Local install from a checkout or tap:
#   brew install --formula ./packaging/macos/sfoltire.rb
#
# Note: Homebrew's bundled `pgvector` formula targets the latest PostgreSQL
# major (@18+), whereas sfoltire targets PostgreSQL 17. Run `scripts/install.sh`
# (or build pgvector v0.8.7 with `PG_CONFIG=$(brew --prefix postgresql@17)/bin/pg_config`)
# to install `vector.so` into `postgresql@17`.
class Sfoltire < Formula
  desc "100% offline OpenAI-compatible Context Gateway, 4-leg RAG, and Truth Ledger"
  homepage "https://github.com/jonidimo/sfoltire"
  version "0.2.1"
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/jonidimo/sfoltire/releases/download/v#{version}/sfoltire-macos-arm64.tar.gz"
      # Replace with the release's SHA256SUMS.txt entry for sfoltire-macos-arm64.tar.gz when tagging:
      sha256 :no_check
    else
      url "https://github.com/jonidimo/sfoltire/archive/refs/tags/v#{version}.tar.gz"
      sha256 :no_check
      depends_on "rust" => :build
    end
  end

  depends_on "postgresql@17"

  def install
    if File.exist?("sfoltire")
      bin.install "sfoltire"
    else
      ENV["SQLX_OFFLINE"] = "true"
      system "cargo", "install", *std_cargo_args(path: "crates/sfoltire-gateway")
    end
  end

  service do
    run [opt_bin/"sfoltire", "serve"]
    keep_alive true
    working_dir var/"sfoltire"
    log_path var/"log/sfoltire.log"
    error_log_path var/"log/sfoltire.log"
  end

  def caveats
    <<~EOS
      sfoltire requires PostgreSQL 17 with the `vector` (pgvector v0.8.7) and `pg_trgm` extensions.
      For zero-manual setup (including building pgvector against keg-only postgresql@17):
        curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash

      Once running, open the Web UI at:
        http://127.0.0.1:8083
      And point your coding harness or OpenAI-compatible client to:
        http://127.0.0.1:8083/v1
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/sfoltire --version")
  end
end
