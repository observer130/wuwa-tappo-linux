# CN and GLOBAL integration reference

Use this reference to review an upstream change or reproduce the regional comparison. It is a maintainer document and is excluded from the tarballs. For build instructions see [Building](building.md). For runtime boundaries see [Architecture](architecture.md).

## Upstream discovery

Start at the official [CN download page](https://download-mc-wuwatappo.kurogames-global.com/download/) or [GLOBAL download page](https://download-wutheringwaves-wuwatappo.kurogames-global.com/download/en/). The page configuration and download script lead to a regional activity configuration, resource pointer and manifest. Use `platforms.windows-x86_64`. The two versions can change independently.

| Source | CN | GLOBAL |
| --- | --- | --- |
| Activity configuration | [CN API](https://api-mc-wuwatappo.kurogames-global.com/api/common/activity-config) | [GLOBAL API](https://api-wutheringwaves-wuwatappo.kurogames-global.com/api/common/activity-config) |
| Asset origin | `https://mc-wuwatappo.kurogames-global.com` | `https://wutheringwaves-wuwatappo.kurogames-global.com` |
| Version pointer | [latest_host.json](https://mc-wuwatappo.kurogames-global.com/app/json-host/latest_host.json) | [latest-global_host.json](https://wutheringwaves-wuwatappo.kurogames-global.com/app/json-host/latest-global_host.json) |
| Manifest under `/app/version-json/` | `latest.json` | `latest-global.json` |
| Installer provenance | [CN lock](../upstream-cn.json) | [GLOBAL lock](../upstream-global.json) |
| Contract evidence | [CN snapshot](../tests/contracts.json) | [GLOBAL snapshot](../tests/contracts-global.json) |

Never try the CN filename on the GLOBAL origin as a fallback. The API must return the selected asset origin. The manifest supplies a URL and signature. The lock also records size and a locally calculated SHA-256. The sync tool does not independently verify the Tauri signature.

### Reference samples

These identifiers describe the two Windows x64 1.0.6 samples. For other versions, consult the current locks and snapshots.

| Property | CN | GLOBAL |
| --- | --- | --- |
| File | `WuwaTappo-cn_1.0.6_x64-setup.exe` | `WuwaTappo-global_1.0.6_x64-setup.exe` |
| Bytes | 202095328 | 202111712 |
| SHA-256 | `c6d9897a1ff42b214f6a15b2acd1e918dae4cfbc90cd38b7e6af240ba6da6323` | `ed5ea0871b1fca6cc86d41d7fe7e1e85fc7083cb937873669d212754e65ad72c` |
| Asset digest | `e086bf28321dc0c9964cd5dca31ec03df99015982378e851aee7aa506a3d3d9f` | `d75f6d8228e36db98a574f87acb36f4dad3fa3d593dfaef7ed1831935db42bfc` |
| Entry | `index-xsA2MGQ8.js` | `index-0FdLwWnc.js` |

Use `npm run assets:sync -- --region global --installer /path/to/global-setup.exe` and its CN equivalent to verify local samples and extract static resources. The GLOBAL sample yields 131 files and 201 static references. Run `npm run contract:check:all` on the untouched trees. Compare scopes, schemas, call sites and dynamic calls. Some schemas are manual and require checking against the real caller.

## Contract differences

| Inventory | CN | GLOBAL | Review point |
| --- | ---: | ---: | --- |
| Routes | 9 | 9 | Seven desktop windows plus installer and uninstaller |
| Runtime commands | 58 | 58 | Compare the complete name set and IPC scopes |
| Installer commands | 9 | 11 | GLOBAL also queries preferred system languages and installed locale |
| Plugin commands | 116 | 120 | Deep-link retrieval and three installer dialog operations |
| Named events | 70 | 71 | GLOBAL adds `deep-link://new-url` |
| Dynamic calls | 19 | 19 | Review each expression on update |

The GLOBAL dialog wrapper `index-C15AoDbh.js` is imported from the installation route `index-BT_yS7Ok.js`. Desktop windows do not require dialog permissions. The main entry does register the overseas deep-link listener. Keep that capability local to `main`.

Six payload schemas carry different environment constants. Check `load_key_press_count`, `save_key_press_count`, `load_cumulative_click_count`, `save_cumulative_click_count`, `load_reset_click_archive` and `reset_local_data`. Keep both account and environment keys. CN uses `cn-cn-prod` and GLOBAL uses `global-global-prod`.

## Services and authentication

The 1.0.6 samples expose 25 common HTTP method and path-prefix combinations for sign-in, player queries, renewal, inventory, crafting, chests and rooms. Static path matches say nothing about account compatibility, dynamic suffixes or live responses. GLOBAL browser login sends `is_domestic=0` to `api/auth/player/query` and `api/auth/login`. Keep both regions' official HTTP implementations.

The GLOBAL Socket.IO module `index-Cacuf2dR.js` defaults to its API origin and `/socket.io`. The caller may also supply `wsUrl` and `socketPath`. Check websocket transport, Engine.IO version and handshake against the selected endpoint before enabling any new origin. Keep the native allowlist limited to one host. Test cross-region, lookalike, insecure, userinfo, port, fragment and path rejection in both layers. Use [the live checks](building.md#prepare-and-test-with-cargo) to verify a fresh session after reconnect.

The [GLOBAL login page](https://login-wutheringwaves-wuwatappo.kurogames-global.com/login/) receives state, scheme and language. The callback target is `wuwa-buddy://auth/callback`. The official parser accepts multiple representations. Linux restricts the route and preserves query encoding. The official main window validates state, expiry and consumption before using the access token and account ID. See [browser callbacks](architecture.md#global-browser-callbacks).

## Locale matrix

| UI | Internal value | Dictionary key | Login SDK |
| --- | --- | --- | --- |
| English, French, German, Spanish, Thai | `en fr de es th` | Same | Same |
| Traditional Chinese | `tw` | `tw` | `zh-Hant` |
| Japanese | `jp` | `jp` | `ja` |
| Korean | `kr` | `kr` | `ko` |
| Portuguese | `pt` | `pt_br` | `pt-BR` |

Selection starts with `wuwatappo-locale`, then the language cookie, browser preferences and English. Taiwanese, Hong Kong and Hant language tags select Traditional Chinese. The [dictionary index](https://wutheringwaves-wuwatappo.kurogames-global.com/app/json-host/dict_host.json) can list additional keys. The upstream selector defines the supported UI languages.

## Review checklist

- Reconcile cookie, login-ready, chest, About, title, restart, session, network and cursor patches against each new tree. Reject missing or duplicate anchors. Keep domestic SDK and recent-account code limited to CN.
- Exercise cold and warm callbacks, the listener registration gap, a hidden main window, stale state, cancellation, duplicate delivery, restart and malformed input. Inspect redacted logs. Never record callback contents.
- Check language persistence, reused auxiliary windows, tray submenus, long translations, glyph coverage, fractional scaling, XShape, F9 and mouse and controller counting.
- Verify account and room behavior separately from public transport checks. Record only redacted results. See [verification scope](troubleshooting.md#global-verification).
- Build both packages from real assets and smoke-test clean extractions. Follow the [paired release procedure](building.md#prepare-a-paired-release).
