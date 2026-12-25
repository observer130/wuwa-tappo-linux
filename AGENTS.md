# AGENTS.md

Keep durable development constraints here. Leave out version history, completed tasks and temporary plans.

## Behavior

- Use the official frontend pinned by the selected `upstream-<region>.json` (`cn` or `global`) and its native behavior as the reference. Check the frontend contract and official package behavior before adding or changing commands, events or payloads. Do not invent protocols or interactions.
- Make Linux limitations explicit and document them in `docs/troubleshooting.md`.
- Keep the official frontend statically embedded in the binary. Do not switch to remote loading, introduce Wine or virtual machines, or rewrite the business frontend.

## Official resources and networking

- Never commit the official frontend, Windows installers, accounts, cookies or click records. Keep `frontend/`, `build/`, `bin/` and `dist/` local.
- Fetch installers only from the selected regional lock. Verify size and SHA-256. For lock updates use only that region's official activity configuration, asset origin, pointer and manifest. Reject redirects and cross-region fallback. Review the new lock and contract snapshot. Extract PE resources statically without executing the installer.
- Use exact frontend patch anchors and check match counts. Fail the build on mismatch. Never silently skip or loosen matches.
- Allow only the selected region's single verified official WebSocket endpoint and fixed path per build. Keep unverified regions disabled. Never forward cookies, Origin or arbitrary headers or turn the proxy into a general network outlet.
- Redact logs before writing to disk. Do not add telemetry, background uploads or additional network destinations. The Linux updater may only query the fixed observer130/wuwa-tappo-linux GitHub latest release and its regional asset API, with one HTTPS asset redirect to release-assets.githubusercontent.com. Require pinned Ed25519 verification and SHA-256 before extracting. Never commit signing secrets.

## Platform

- Target x86_64 Linux, X11/XWayland, WebKitGTK 4.1 and GTK 3. Global keyboard, mouse and controller monitoring depends on the `input` group.
- Preserve single-instance locking and close-to-tray behavior. With a tray, closing only hides the main window. Exit must save counts and disconnect sockets. Without a tray, closing must quit rather than leave an inaccessible process.
- Preserve the physical-to-CSS pixel conversion at the XShape boundary when changing windows, pointers or hit regions. Test fractional scaling.
- Preserve log redaction, private storage permissions and WebSocket source checks.

## Development workflow

- `dev` is the integration branch. Start short-lived branches from the latest `dev` for features, fixes, documentation and release work. Use `feat/`, `fix/`, `docs/`, `chore/` or `release/` followed by a topic.
- After completing the branch and passing validation, merge with `git merge --no-ff <branch>` into `dev`. Do not fast-forward feature merges.
- Preserve merge commits on `dev` and `main`. Place release tags on the release commit on `main`. Never move or recreate a pushed tag.

## Validation

Run these checks from the repository root before committing.

```bash
npm test
cargo fmt --check --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml
```

Never delete tests, weaken assertions or skip contract checks to make validation pass. Without official assets, `npm run scaffold` permits compile checks only. Never release scaffold output.

## Releases

1. Complete pre-release review and validation on `dev`.
2. Branch `release/v<version>` from `dev`. Update `package.json`, `package-lock.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock` and `src-tauri/tauri.conf.json` in one commit.
3. Explicitly select both regions. Follow `docs/building.md` to check each contract with real assets, build, package, verify each local `.sha256` and smoke-test both extractions. Both packages share a Linux version. Upstream versions can differ. Stop publication if either region fails.
4. Write `dist/RELEASE_NOTES-v<version>.md` locally using the format below. Keep `dist/` out of git. Sign the final notes and both verified archives with `node scripts/sign-update.mjs sign "$pair"` as documented in `docs/building.md`. Stop on signing failure. Do not edit signed notes.
5. Merge the release branch into `dev` and then `dev` into `main` with `--no-ff` for both merges. Create an annotated `v<version>` tag on the release commit on `main`. Push `main` and the tag.
6. Use `gh release create v<version> <cn-tarball> <global-tarball> --verify-tag --title "v<version>" --notes-file dist/RELEASE_NOTES-v<version>.md`. Upload only the two tarballs. Keep checksums local. Add `--prerelease` for prereleases.
7. Fast-forward `dev` to `main` after publishing and push `dev`.

### Release notes

- Use the GitHub release title for the version. Omit an H1. Match the tag, title and notes filename exactly.
- Provide linked Chinese and English sections in the same body. Include both upstream versions. Label items that apply only to CN or only to GLOBAL; unlabelled items apply to both.
- Use level-three headings in this order, omitting empty categories. Use the Chinese equivalents of New Features, Improvements, Bug Fixes and Other Changes in the Chinese section.
- Order items by impact. Write one sentence per item and credit external contributors with a trailing ` @handle`.

## Documentation

Maintain English and Simplified Chinese READMEs with reciprocal links. Use English for other documentation apart from bilingual release notes. Document current behavior, dependencies, limitations and maintenance procedures. Avoid change histories, completion lists, roadmaps and temporary status in the READMEs and `docs/`. Update documentation with behavior, dependency or platform changes. Keep troubleshooting entries reproducible.
