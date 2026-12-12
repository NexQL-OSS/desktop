// @ts-check
import { defineConfig } from "astro/config";
import preact from "@astrojs/preact";
import sitemap from "@astrojs/sitemap";

// Static site. Pages are built from the shared NexQL design canvas (src/canvas): Preact renders
// them to HTML at build time and hydrates the live demos.
export default defineConfig({
  site: "https://nexql-desktop.astrx.dev",
  integrations: [preact(), sitemap()],
  build: { assets: "_astro" },
});
