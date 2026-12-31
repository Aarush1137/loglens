class Loglens < Formula
  desc "Analyse huge log files fast — streaming, parallel, TUI"
  homepage "https://github.com/Aarush1137/loglens"
  url "https://github.com/Aarush1137/loglens/archive/refs/tags/v0.2.0.tar.gz"
  license "MIT"
  depends_on "rust" => :build
  def install
    system "cargo", "install", *std_cargo_args
  end
  test do
    assert_match version.to_s, shell_output("#{bin}/loglens --version")
  end
end
