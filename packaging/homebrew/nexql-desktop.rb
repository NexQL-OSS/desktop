# Homebrew cask for NexQL Desktop. Lives in a tap (NexQL-OSS/homebrew-tap,
# Casks/nexql-desktop.rb); see packaging/README.md. The two sha256 values are
# rewritten by packaging/update-manifests.sh, do not edit them by hand.
cask "nexql-desktop" do
  arch arm: "arm64", intel: "x86_64"

  version "0.3.0"
  sha256 arm:   "7e962bed5b272a458a14b2b532c39716c94da538d34750bd6894b0caf004d7be",
         intel: "d00e6c40491f738a0b9f2e960784698d5851856b5a1867df97dfb95d704ad9ad"

  url "https://github.com/NexQL-OSS/desktop/releases/download/v#{version}/nexql-desktop-macos-#{arch}.dmg",
      verified: "github.com/NexQL-OSS/desktop/"
  name "NexQL Desktop"
  desc "Native PostgreSQL workbench, read-only by default"
  homepage "https://nexql.astrx.dev/desktop"

  livecheck do
    url :url
    strategy :github_latest
  end

  # Info.plist: LSMinimumSystemVersion 13.0
  depends_on macos: ">= :ventura"

  app "NexQL Desktop.app"
  # Lets AI tools attach: `nexql-desktop attach`.
  binary "#{appdir}/NexQL Desktop.app/Contents/MacOS/nexql-desktop"

  # The app refuses to replace a copy that Homebrew owns, so `brew upgrade`
  # is the update path (crates/nexql-desktop/src/updater.rs).
  #
  # config.toml, themes, snippets, notebooks, exports and the schema index stay:
  # they are the person's own, or shared with nexql-mcp and the VS Code
  # extension (docs/adr/006).
  zap trash: [
    "~/.config/nexql/keymap.json",
    "~/.config/nexql/mcp-clients.json",
    "~/.config/nexql/settings.json",
    "~/.local/share/nexql/diagnostics",
    "~/.local/share/nexql/pg-tools",
    "~/.local/share/nexql/search",
    "~/.local/share/nexql/spill",
    "~/.local/share/nexql/state-key.json",
    "~/.local/share/nexql/state.db*",
    "~/.local/share/nexql/telemetry-id",
    "~/.local/share/nexql/told-about-app",
    "~/.local/share/nexql/updates",
    "~/Library/Application Support/nexql",
    "~/Library/Application Support/dev.nexql.desktop",
    "~/Library/Caches/dev.nexql.desktop",
    "~/Library/Preferences/dev.nexql.desktop.plist",
    "~/Library/Saved Application State/dev.nexql.desktop.savedState",
  ]
end
