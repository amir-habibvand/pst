# typed: strict
# frozen_string_literal: true

# Homebrew formula. Copy it to Formula/pst.rb in the repository "homebrew-tap".
# After tagging a new release, update url and sha256: curl -L <url> | shasum -a 256
class Pst < Formula
  desc "Keyboard-first clipboard manager"
  homepage "https://github.com/amir-habibvand/pst"
  url "https://github.com/amir-habibvand/pst/archive/refs/tags/v0.1.3.tar.gz"
  sha256 "c687356900a58068939b55e05588a4543216c694866718247ee482705f0d508d"
  license "GPL-3.0-only"
  head "https://github.com/amir-habibvand/pst.git", branch: "main"

  depends_on "rust" => :build
  depends_on macos: :sonoma

  def install
    system "scripts/bundle.sh", prefix
    bin.install_symlink prefix/"Pst.app/Contents/MacOS/Pst" => "pst"
  end

  def caveats
    <<~EOS
      Start Pst with:
        pst start
      Then press Control-Shift-V to see what you copied.

      To teach Claude Code, Codex and other AI agents to use it:
        pst skill install
    EOS
  end

  test do
    ENV["PST_DIR"] = testpath/"data"
    system bin/"pst", "add", "hello"
    assert_match "hello", shell_output("#{bin}/pst search hello")
  end
end
