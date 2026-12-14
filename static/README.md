# Static assets

Embedded into the binary at build time (`include_str!` in `src/ui/mod.rs`)
and served under `/static/`. No JavaScript build step.

- `htmx-2.0.4.min.js`: [htmx](https://htmx.org) 2.0.4, BSD Zero Clause
  License, unmodified `dist/htmx.min.js`. SHA-256:
  `e209dda5c8235479f3166defc7750e1dbcd5a5c1808b7792fc2e6733768fb447`.
  Verify against `https://unpkg.com/htmx.org@2.0.4/dist/htmx.min.js`.
  To upgrade, replace the file, rename it with the new version and update
  the name in `src/ui/mod.rs` and `templates/base.html`.
- `app.css`: the UI stylesheet.
