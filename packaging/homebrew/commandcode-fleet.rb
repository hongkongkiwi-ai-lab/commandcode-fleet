class CommandcodeFleet < Formula
  desc "Multi-account Command Code provider and native passthrough proxy"
  homepage "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet"
  version "0.3.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_RELEASE_SHA256"
    else
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_RELEASE_SHA256"
    end
  end

  on_linux do
    url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-x86_64-unknown-linux-musl.tar.gz"
    sha256 "REPLACE_WITH_RELEASE_SHA256"
  end

  def install
    bin.install "commandcode-fleet"
  end

  test do
    assert_match "commandcode-fleet", shell_output("#{bin}/commandcode-fleet --version")
  end
end
