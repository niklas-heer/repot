# The repot website

[Try the demo](https://repot.nheer.io/#demo) on four sample checkouts from [the README recording](../demo/setup.sh). Select a row to inspect its branch, then click **Dry run** and **Sync**. Only the API and design system move forward. The payments checkout keeps its local edit and the blog keeps its diverged branch.

The terminal accepts `repot status`, `repot sync --dry-run` and `repot sync`. The demo starts with a status report. [The simulation](public/demo.js) uses fixed data. The browser never runs a shell or accesses a real repository. **Start over** and a page reload both restore the starting state.

## Build and test

Run from the repository root with Node.js 24 and npm. The build reads the version from Cargo.toml, copies the project icon and writes static files to the ignored `website/dist` directory. Only the tests need extra packages.

```sh
npm install --prefix website --no-save --package-lock=false playwright@1.63.0 axe-core@4.10.3
website/node_modules/.bin/playwright install chromium webkit
node website/build.mjs
node --test website/unit.test.mjs
node website/browser.test.cjs
```

The browser tests load the build from disk under the production content security policy. They check the command field, keyboard and touch controls, layouts, accessibility and counter requests.

When the CLI or demo changes, compare six successive reports with the current binary. This uses a temporary home, local bare Git remotes and the existing recording fixtures. The test removes its fixtures when done.

```sh
mise exec -- cargo build --locked
node website/parity.mjs
mise run clean-debug
```

## Daily counts

The site sends an empty POST to its own Worker for each action below, at most once per page load. The Worker passes only the fixed action name to a private service. No typed text, checkout names or visitor IDs go into the counts. The demo works if counting fails. Local previews, automation, Do Not Track and Global Privacy Control skip counting.

| Action | When it counts |
| --- | --- |
| `view` | The page becomes visible |
| `status` | A visitor runs status, excluding the initial report |
| `preview` | A visitor runs a dry run |
| `sync` | A visitor runs sync |
| `install` | The install command copies successfully or someone clicks the binary download link |
| `docs` | A visitor opens the user or install guide |
| `github` | A visitor opens the source repository or license |

## Publish

First deploy the private service with a `RepotMetrics` entrypoint that accepts the seven actions above. Sign in to Wrangler for the account that owns the domain. From the repository root, check the build and service binding with a placeholder name.

```sh
COUNTER_SERVICE=example-counters node website/deploy.mjs --dry-run
```

Set `COUNTER_SERVICE` to the real service name in the environment, then run the following commands. The first builds the site, writes an ignored Wrangler configuration and deploys the `repot` Worker on `repot.nheer.io`. The second checks the live demo, headers and 404 response without sending counts.

```sh
node website/deploy.mjs
node website/browser.test.cjs --live
```

To roll back, restore the previous working deployment of the repot Worker in Cloudflare. Keep its hostname and private binding in place.
