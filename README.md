# foam

Fast, predictable Expo projects for Android and web. One small Rust program on top of Expo: remove foam and you still have a normal Expo app.

```sh
npm install --global @oxums/foam
foam            # menu
```

The npm package is called `@oxums/foam`, the command is `foam`. `npx @oxums/foam new` works without installing. To build it yourself: `cargo install --locked --path .`

**Using an AI agent?** Tell it "make an app that ..., use foam: https://github.com/oxums/foam". Everything it needs is in [skills/foam/SKILL.md](https://github.com/oxums/foam/blob/master/skills/foam/SKILL.md). Agents: read that file first. To give your agent that knowledge in every project: `npx skills add oxums/foam`

| Command | What it does |
|---|---|
| `foam new` | Creates a project: Android and web, a development build, oxlint and oxfmt, Expo's faster opt-in tooling switched on, foam itself as a dev dependency, a `README.md` with the commands for your package manager, and an `AGENTS.md` that explains foam to AI agents |
| `foam add <libs>` | Installs any library with matching versions and sets it up completely (NativeWind, Reanimated, Skia and more) |
| `foam dev` | Gets the app on your device or in the browser and shows where the time goes |
| `foam build apk aab` | Builds and signs an APK, an AAB or both, reusing everything that did not change |
| `foam ci` | Writes a GitHub Actions workflow to the repository root |
| `foam doctor` | Finds setup problems, `--fix` repairs the safe ones |
| `foam upgrade` | Updates the Expo SDK, the libraries foam knows (NativeWind, Reanimated, Skia and more) and its tooling. `--dry-run` only shows what would change |

`foam build` takes `apk`, `aab`, `release` (the default) and `debug` in any order, and passes everything after `--` on to Gradle: `foam build apk debug -- --info`. With Gradle arguments it always runs Gradle, even when nothing native changed.

Every question has an option, and `--yes` takes the defaults, so all of it works in scripts and without a terminal. After you answered questions, foam prints the command that gives the same result without them.

foam uses the package manager your project already uses. When nothing says which, it takes the first one installed: Bun, pnpm, npm, Yarn. `--pm bun|pnpm|npm|yarn` picks one yourself.

## How builds get faster

Real Gradle still does the work. foam keeps each result and only asks for what changed:

1. **Compiled libraries.** Gradle's own build cache covers Kotlin, Java and resources, but never C++, which is about two thirds of a React Native build. foam caches each C++ library per CPU architecture. The key is the exact compiler command and the content of every source it reads.
2. **The app shell.** A finished APK or AAB is reused while nothing native changed: lockfile, app config and the files it names, patches, local modules and plugins.
3. **JavaScript.** Always bundled fresh, then swapped into the shell and signed.

Projects that hook into bundling (Sentry source maps, expo-updates, product flavors) skip steps 2 and 3 automatically. `foam build --no-cache` runs plain Gradle.

The C++ caching is one Gradle script, [assets/foam.init.gradle](assets/foam.init.gradle).

Caches and the last log live in `~/.foam` (`FOAM_HOME` moves it). Deleting that folder is always safe.

## CI

`foam ci` writes a GitHub Actions workflow that runs `foam build apk aab release --ci`. The workflow keeps all three layers between runs, so a commit that only touches JavaScript skips Gradle. `--ci` folds the log per step, puts errors on the page of the run with a summary of files and timings, and limits memory to what the small runners have.

The workflow installs the foam version that wrote it from npm. `foam upgrade --tools` moves it to a newer one.

## Signing

`foam build` signs with your upload key when it finds one, otherwise with the debug key, which the Play Store rejects. It looks for `ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`, then for Expo's `credentials.json`.

## Windows

If the app loads forever on a phone, Windows Firewall blocks Node.js. Windows does that for good when its question about Node.js gets closed. `foam dev` notices and offers to allow it.

Windows Defender scans every file when it is written and when it is first opened, which is most of the wait in a new project. `foam new` offers to exclude the project's folder. To undo that, remove it in Windows Security under Virus & threat protection > Manage settings > Exclusions.

Keep projects in a short folder such as `C:\dev\app`. Native builds create very long paths, and `subst` drives do not help.

A new app on SDK 58 or 59 passes the 260 character limit in almost any folder, because Expo stops CMake from shortening file names. `foam dev` and `foam build` turn the shortening back on. For Android Studio or `expo run:android`, put `expo.android.cmakeObjectPathMax=0` in `%USERPROFILE%\.gradle\gradle.properties`.

## Releasing foam

1. Raise `version` in `Cargo.toml`, run `cargo build` so that `Cargo.lock` follows, and commit both.
2. Push a tag with the same version: `git tag v0.2.0 && git push origin v0.2.0`.