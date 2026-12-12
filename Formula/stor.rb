class Stor < Formula
  desc "A simpler GNU Stow alternative in Rust"
  homepage "https://github.com/levinion/stor"
  version "0.5.0"
  license "GPL-3.0-only"

  on_macos do
    on_arm do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-macos-arm64.tar.gz"
      sha256 "5ded5711cd6a935ebe9769737b20e8e59828af47dbef166cc0d62ec6a1236a54"
    end

    on_intel do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-macos-x86_64.tar.gz"
      sha256 "d570ab191c2452245a5bccbb2807cf82ba5aa2d9683d7a189c5c5330f3d70210"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/levinion/stor/releases/download/v#{version}/stor-#{version}-linux-x86_64.tar.gz"
      sha256 "a1a3737694c527422de2e33e3b817143ecb270b32ce8af793546f892ea6faa44"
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
