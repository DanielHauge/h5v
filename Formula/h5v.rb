class H5v < Formula
  desc "Terminal HDF5 viewer with matrix/chart/image previews"
  homepage "https://github.com/DanielHauge/h5v"
  version "0.16.1"
  license "Apache-2.0"

  on_macos do
      url "https://github.com/DanielHauge/h5v/releases/download/v0.16.1/h5v-aarch64-apple-darwin-v0.16.1.tar.gz"
      sha256 "8e4b14b0d02bd31514cd60ced60a3148d779a7acbdd687b6643db00d70f0ea7a"
  end

  on_linux do
    url "https://github.com/DanielHauge/h5v/releases/download/v0.16.1/h5v-x86_64-unknown-linux-gnu-v0.16.1.tar.gz"
    sha256 "33a691b59ad566c513ed36b9b6a4ce186d4dcecc26f28cd34f955efa91656e55"
  end

  def install
    bin.install "h5v"
  end

  test do
    assert_match "HDF5 terminal viewer", shell_output("#{bin}/h5v --help")
  end
end
