#!/bin/sh
# Flatpak points these two into its own folder for the app. NexQL shares its
# profiles and schema index with the VS Code extension and nexql-mcp, so it
# has to look where they do. Only the nexql folders are let in (the manifest).
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_DATA_HOME="$HOME/.local/share"
exec /app/libexec/nexql-desktop "$@"
