class H5v < Formula
  desc "Terminal HDF5 viewer with matrix/chart/image previews"
  homepage "https://github.com/DanielHauge/h5v"
  version "0.17.0"
  license "Apache-2.0"

  on_macos do
      url "https://github.com/DanielHauge/h5v/releases/download/v0.17.0/h5v-aarch64-apple-darwin-v0.17.0.tar.gz"
      sha256 "1fe4ad5fb8efe8212f39450db6dd0f9a7116c7f91c136adcf65a11acc47ae3c3"
  end

  on_linux do
    url "https://github.com/DanielHauge/h5v/releases/download/v0.17.0/h5v-x86_64-unknown-linux-gnu-v0.17.0.tar.gz"
    sha256 "96fe1466df03bbb5798f7758d82dcb00e7c8fad47a6d2e432f1c628b8b48bd11"
  end

  def install
    bin.install "h5v"
  end

  test do
    assert_match "Version: #{version}", shell_output("#{bin}/h5v --help")
  end
end
