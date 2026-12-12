class Stor < Formula
  desc "A simpler GNU Stow alternative in Rust"
  homepage "https://github.com/levinion/stor"
  version "0.6.0"
  license "GPL-3.0-only"

  on_macos do
    on_arm do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-macos-arm64.tar.gz"
      sha256 "93335db313c1467ca02564e00ff714961923295a6710ec0f31d1edab588534e4"
    end

    on_intel do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-macos-x86_64.tar.gz"
      sha256 "2825ef45a4e39d7a601cc89a0d1f7b57e16be9cfe4210fc18a217046324bfb0b"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-linux-x86_64.tar.gz"
      sha256 "6298fade8b16d3b6ded95dae2b0cf4e000e5e7eec75ca62551a338142155644d"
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
