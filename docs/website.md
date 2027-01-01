# Claux website

[claux.getmoist.dev](https://claux.getmoist.dev/) is served from this repository
by [GitHub Pages](https://github.com/ducks/claux/actions/workflows/pages.yml).
Run the commands below from the repository root.

## Local preview

The six pages under `site/` use Zola (tested with 0.23.6), Python 3 and the
site Nix shell. From a clean checkout, run `nix-shell site/shell.nix`, then
`make site-check` for a local build and offline checks. `make site-dev` serves
a live preview at <http://127.0.0.1:14126/>. Run `cd site && zola check` to
also check external links. These commands do not deploy.

Local preview requires the authorized Claux design kit at
`~/Downloads/Claux-Homepage-Assets.zip` and Soft Serve assets installed in
`../generalpurpose.design/static` (GPD revision `dd9dafa`). Override these
locations with `CLAUX_KIT` and `GPD_STATIC`. The manifest pins exact files.
The fonts are licensed for use on claux.getmoist.dev. Keep the private kit,
staged webfonts and generated `site/public/` out of Git. The site build includes
only the webfonts needed for rendering.

## Deployment

The Claux Pages workflow deploys changes under `site/` or to the workflow
itself on main. It also supports manual runs on main. The five webfonts are
base64-encoded GitHub Actions secrets named after their uppercase filenames
with dots and hyphens replaced by underscores. The build verifies these and
the tracked production artwork against `site/assets.sha256` before publishing
to https://claux.getmoist.dev/. No analytics endpoint is configured.

The custom domain uses a CNAME from `claux.getmoist.dev` to `ducks.github.io`.
GitHub Pages manages the certificate and enforces HTTPS. After deployment,
verify the custom hostname and the changed routes. Publishing the website
does not release a new CLI version.

## Browser checks

Serve the built output in one terminal.

```sh
python3 -m http.server 14126 --bind 127.0.0.1 --directory site/public
```

In a second terminal, use the Moist development tools
for optional Chromium checks. From the repository root run

```sh
NODE_PATH="$PWD/../getmoist.dev/node_modules" CHROMIUM="$(command -v chromium)" \
  PROOFS=/tmp/claux-previews node site/browser.cjs
```

The browser checks use Playwright 1.65.1 and @axe-core/playwright 4.14.0.
They exercise navigation, themes, accessibility, clipboard handling and
responsive layouts. Omit `PROOFS` to skip screenshot output.
