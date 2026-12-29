# nori plugins

This repository holds the official and community plugins listed in nori's built-in plugin catalog. Each
plugin is a WebAssembly component built with nori's plugin SDK. To learn how plugins work and how to write
one, see [Plugins](https://github.com/norifm/nori/blob/master/docs/developers/plugins.md) in nori's
developer docs.

## The plugins

| Plugin | What it adds | Extension points |
|---|---|---|
| `discord-presence` | Shows the song you're playing on your Discord profile, from the desktop app | `hooks`, `lifecycle` |
| `mix-tuning` | AutoMix's longest mix, tempo change and parts, past what its style sets | `lifecycle` (overrides) |
| `moving-covers` | An album's moving cover from Apple Music, in the player | `slots` |
| `music-assistant` | Browse Music Assistant and play here with Sendspin or on connected speakers and groups | `provider`, `receiver`, `lifecycle`, `hooks`, `account` |
| `ratings` | Rate songs and albums on a Subsonic server from their menu | `slots` |
| `sony` | Battery, noise control and settings for Sony headphones | `device-control`, `hooks`, `lifecycle` |
| `soundcloud` | SoundCloud as a kind of profile | `provider` |
| `soundcore` | Battery, noise control and settings for Soundcore headphones | `device-control`, `hooks`, `lifecycle` |
| `usb-dac` | Read and save onboard EQ and adjust USB DAC settings | `onboard-eq`, `lifecycle` |
| `youtube-music` | YouTube Music as a kind of profile | `provider` |

Each plugin's `README.md` is what listeners read on its page in nori.

Plugins for nori's developers (its checks' fixtures, examples, our own hardware) are in
[nori-dev-plugins](https://github.com/norifm/nori-dev-plugins).

## Submit a plugin

To list a plugin in nori's built-in catalog, fork this repository, add your plugin crate to the workspace,
and open a pull request:

1. Add the crate directory to `members` in `Cargo.toml`, and inherit `edition.workspace = true`,
   `license.workspace = true` (MIT), and `nori-plugin-sdk.workspace = true`.
2. Set `authors` in your plugin's `Cargo.toml`.
3. Pick a plugin ID in your `Manifest`:
   - Use `community.<name>` for new plugins.
   - If you are moving an existing standalone plugin into this repo, keep its reverse-DNS ID so existing
     installs continue to update cleanly.
   - `fm.nori.*` is reserved for nori's own plugins. Once published, a plugin ID is permanent.
4. Include `README.md`, `strings/en.toml` (with `name` and `about`), and optionally `icon.svg` and
   `icon.png`.
5. Run `cargo test --workspace --locked`, `python3 tools/pack.py <plugin>`, and `python3 tools/check.py`
   before opening the PR. Do not edit `index.json` by hand.

To publish an update, bump `version` in your plugin's `Cargo.toml` and open a PR. Maintainers review every
PR, merge it, and push the `<plugin>-<version>` tag to build and publish the release. Because plugins here
are MIT-licensed, nori maintainers may also patch community plugins directly to keep them compatible with
new plugin APIs or to add support for new nori features.

If you prefer to keep a separate repository or use another license, you can host your own `index.json`
repo instead; see
[How plugins reach listeners](https://github.com/norifm/nori/blob/master/docs/developers/plugins.md#how-plugins-reach-listeners).

## Build a plugin

The toolchain is pinned in `rust-toolchain.toml`, with the `wasm32-wasip2` target. To build one plugin
and pack it into `dist/`, run:

```sh
python3 tools/pack.py soundcore
```

`tools/pack.py` with no names packs every plugin, into `dist/<plugin>-<version>.noriplugin`. To try one,
install the file in nori with **Install from file** on the **Get plugins** page.

The SDK comes from nori's repository, at the commit that `Cargo.lock` names. To move it to nori's newest
commit, run `cargo update -p nori-plugin-sdk`. To build against your own nori checkout while you change
the SDK, run:

```sh
cargo build --config 'patch."https://github.com/norifm/nori".nori-plugin-sdk.path="../nori/crates/plugin-sdk"'
```

That command rewrites `Cargo.lock` to the local path. Do not commit that change.

## Release a plugin

1. In the plugin's `Cargo.toml`, set the new `version`, and commit.
2. Push the tag `<plugin>-<version>`, for example `soundcore-0.11.0`.

The release workflow (`.github/workflows/release.yml`) checks that the tag matches the plugin's
`Cargo.toml` and runs the plugin's tests. It then packs the plugin, makes a GitHub release with the
package, and commits the new version to `index.json` on `main`. Nobody writes `index.json` by hand.

Packing is deterministic. To check a release, pack its tag again and compare the sha256 with the one in
`index.json`.

`python3 tools/pack.py --links` points each plugin in `index.json` at its README and icon on `main`,
and builds nothing. Each plugin's `icon.svg` is its icon's source.

## The repo

nori reads `index.json` from this repository's `main` branch, and offers the newest version of each
plugin that its plugin API runs. Any static host can serve another repo of the same shape, and users add
it by the address of its `index.json`. The index format, signatures and API versions are in the
[plugin reference](https://github.com/norifm/nori/blob/master/docs/developers/plugin-reference.md).

## License

MIT; the full text is in [LICENSE](LICENSE). `soundcore` is derived from OpenSCQ30 and remains
GPL-3.0-or-later.
