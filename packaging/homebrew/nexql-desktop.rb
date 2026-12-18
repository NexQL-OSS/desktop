# Homebrew cask for NexQL Desktop. Lives in a tap (NexQL-OSS/homebrew-tap,
# Casks/nexql-desktop.rb); see packaging/README.md. The two sha256 values are
# rewritten by packaging/update-manifests.sh, do not edit them by hand.
cask "nexql-desktop" do
  arch arm: "arm64", intel: "x86_64"

  version "0.2.1"
  sha256 arm:   "0000000000000000000000000000000000000000000000000000000000000000",
         intel: "0000000000000000000000000000000000000000000000000000000000000000"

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
  zap trash: [
    "~/.config/nexql",
    "~/.local/share/nexql",
    "~/Library/Application Support/nexql",
    "~/Library/Application Support/dev.nexql.desktop",
    "~/Library/Caches/dev.nexql.desktop",
    "~/Library/Preferences/dev.nexql.desktop.plist",
    "~/Library/Saved Application State/dev.nexql.desktop.savedState",
  ]
end
