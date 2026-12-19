# Project-branded GitHub Pages migration

Target: `https://opencode-rs.github.io/` (not active yet).

The existing repository and source history remain under their current owner. The GitHub organization `opencode-rs` must be created by an authorized account through GitHub's organization-creation interface. Then create a public repository named `opencode-rs.github.io` in that organization. Copy the static `site/` contents into the root of that repository and configure GitHub Pages. Before publishing, replace the current Pages project URL in `index.html`, `robots.txt`, and `sitemap.xml` with the project-branded target. The existing Pages project can redirect after the new site is live. Keep canonical URLs pointing to a live site during migration; do not index a non-existent destination.

The design is original and uses a similar dark, developer-focused visual language to the official OpenCode website without copying upstream source, logos, or assets. Keep the independent-port and upstream MIT notices visible.

The project organization and public website repository were created on 2026-12-19. The canonical URL is now `https://opencode-rs.github.io/`. The original source repository remains under its existing owner.
