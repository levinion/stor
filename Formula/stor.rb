class Stor < Formula
  desc "A simpler GNU Stow alternative in Rust"
  homepage "https://github.com/levinion/stor"
  version "0.4.0"
  license "GPL-3.0-only"

  on_macos do
    on_arm do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-macos-arm64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end

    on_intel do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-macos-x86_64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-linux-x86_64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  def install
    bin.install "stor"
    zsh_completion.install "completions/zsh/_stor"
  end

  test do
    assert_match "stor version", shell_output("#{bin}/stor --version")
  end
end
