class CommandcodeFleet < Formula
  desc "Multi-account Command Code provider and native passthrough proxy"
  homepage "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet"
  version "0.3.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "196d333ce489374c22e24873c4095de836ff0f4a6c0dccff82e8b4b987f1c78d"
    else
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "76b71055301dd8e3eea44090f274b1b86cbe40ed3a55af8904f4665e2d9a20ca"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "f12c70afc7b07cbe4ab242cbff8dfe6e27f40615e4ea06264d40792943debe96"
    else
      url "https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/releases/download/v#{version}/commandcode-fleet-v#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "235164fc1199c2ed49eb11f17c9ede599a37f2b9bdfcad7e7ce41ad29b86e74d"
    end
  end

  def install
    bin.install "commandcode-fleet"
  end

  test do
    assert_match "commandcode-fleet", shell_output("#{bin}/commandcode-fleet --version")
  end
end
