# Release template. Generate the installable Cask with packaging/release.py.
cask "cito" do
  version "__VERSION__"
  sha256 "__SHA256__"

  url "https://github.com/Tefx/cito/releases/download/v#{version}/Cito-macos-arm64.dmg"
  name "Cito"
  desc "Cross-harness agent and human signaling network"
  homepage "https://cito.tefx.one/"

  depends_on arch: :arm64
  depends_on macos: :ventura

  # Homebrew owns the installed app and both command links, including custom appdir installs.
  app "Cito.app"
  binary "#{appdir}/Cito.app/Contents/MacOS/Cito", target: "cito"
  binary "#{appdir}/Cito.app/Contents/MacOS/Cito", target: "cito-mcp"

  uninstall launchctl: "com.tefx.cito.daemon",
            quit:      [
              "one.tefx.cito",
              "one.tefx.cito.ui",
            ],
            delete:    "~/Library/LaunchAgents/com.tefx.cito.daemon.plist"

  zap trash: "~/.cito"
end
