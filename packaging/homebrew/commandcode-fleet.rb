class CommandcodeFleet < Formula
  desc "Multi-account Command Code provider and native passthrough proxy"
  homepage "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet"
  version "0.2.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-macos-arm64.tar.gz"
      sha256 "REPLACE_WITH_RELEASE_SHA256"
    else
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-macos-x86_64.tar.gz"
      sha256 "REPLACE_WITH_RELEASE_SHA256"
    end
  end

  on_linux do
    url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-linux-x86_64.tar.gz"
    sha256 "REPLACE_WITH_RELEASE_SHA256"
  end

  def install
    bin.install "commandcode-fleet"
  end

  test do
    assert_match "commandcode-fleet", shell_output("#{bin}/commandcode-fleet --version")
  end
end
