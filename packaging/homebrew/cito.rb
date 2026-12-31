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

  launch_agent = "com.tefx.cito.daemon"
  launch_agents_dir = "#{Dir.home}/Library/LaunchAgents"
  profile_labels = Dir.glob("#{launch_agent}.*.plist", base: launch_agents_dir)
                      .grep(/\A#{Regexp.escape(launch_agent)}\.[0-9a-f]{64}\.plist\z/)
                      .map { |file| File.basename(file, ".plist") }
  launch_agents = [launch_agent, *profile_labels]

  uninstall launchctl: launch_agents,
            quit:      [
              "one.tefx.cito",
              "one.tefx.cito.ui",
            ],
            delete:    launch_agents.map { |label| "~/Library/LaunchAgents/#{label}.plist" }

  zap trash: "~/.cito"
end
