---
name: foam
description: Create, run, build and ship Expo (React Native) apps for Android and web with the `foam` command line tool. Use it when someone asks to make an app with foam, or wants to create an Expo project, add libraries such as NativeWind, Reanimated or Skia, build an APK or AAB, set up GitHub Actions for Android, speed up slow Gradle builds, find out why an Expo project is broken, or upgrade the Expo SDK, and foam is installed or mentioned.
---

# foam

foam is one program on top of Expo. It creates projects, installs libraries with matching versions and finishes their setup, runs the app, builds signed APKs and AABs with caches that make repeat builds fast, and writes the CI workflow. The result is a normal Expo project: every Expo command and document still applies.

It covers Android and web. It does not build for iOS.

## Rules for agents

- **Always pass `--yes`.** foam then never asks anything. Every question has an option, and what you leave out gets a default. foam prints each default it used, for example `· What should CI build? APK`.
- No terminal is needed. With `--yes`, with `CI` set or outside a terminal the output is plain text that never redraws: `→` a step started, `✓` done, `·` information, `!` a warning or something left to do, `✗` the error.
- Read the `!` and `·` lines at the end. They hold what foam could not do itself, such as an API key only the user has. Pass that on to the user.
- Exit codes: `0` worked, `1` failed or problems found, `2` wrong arguments, `130` cancelled.
- The full output of the last long step is in `~/.foam/last.log`. Read it when a step fails and the message is not enough.
- Run foam inside the project folder. It also finds the project from any folder below it, and from the folder directly above it.
- Use `foam add` for libraries instead of `npm install` or `npx expo install`. It picks versions that fit the SDK and edits the config files.
- `foam dev` keeps running. Start it in the background, see below.
- Never ask for passwords, keystores or tokens in the chat, and never write them into files that git tracks. Give the user the command to run in their own terminal.
- `foam <command> --help` lists the options of the installed version.

## Install

```sh
npm install --global @oxums/foam    # then: foam --version
npx --yes @oxums/foam <command>     # or without installing
```

The npm package is called `@oxums/foam`, the command is always `foam`. A project made with `foam new` has it as a dev dependency, so installing the project's packages is enough there. Start that copy with `npx @oxums/foam`, `bun foam`, `pnpm foam` or `yarn foam`, whichever fits the project. To build it from source with Rust: `cargo install --locked --git https://github.com/oxums/foam`.

Runs on Linux and Windows (x64 and arm64) and on Macs with Apple silicon, not on Intel Macs. Needed: Node.js with npm, and Git. For Android builds also the Android SDK (Android Studio, or `ANDROID_HOME`) and a JDK from 17 to 21. foam finds a fitting JDK by itself, even when `JAVA_HOME` points to another one. `foam doctor` inside a project tells what is missing. The web needs neither.

## From request to commands

| The user wants | Run |
|---|---|
| "Make an app for ... with foam" | `foam new my-app --package com.company.myapp --add nativewind,reanimated --ci=false --yes`, then write the app in `src/app` |
| A library in an existing Expo project | `foam add skia mmkv --yes` |
| To see the app in the browser | `foam dev --web --yes` in the background |
| To see it on a phone | `foam dev --yes` in the background, with the phone connected by USB |
| A file to install on a phone | `foam build apk --yes` |
| A file for the Play Store | `foam build aab --yes`, with the upload key, see "Signing" |
| Builds on GitHub | `foam ci --build both --to artifacts --signing release --yes` |
| Faster builds, or to know what is wrong | `foam doctor --yes`, then `foam doctor --fix --yes` |
| Newer versions of Expo and the libraries | `foam upgrade --dry-run --yes`, then `foam upgrade --yes` |

A good order for a new app: `foam new`, write the code, `<pm> run typecheck` and `<pm> run lint`, `<pm> run web:export` as a quick check that it bundles, `foam build apk`, `foam ci`. `<pm>` is the project's package manager.

## Options every command takes

| Option | What it does |
|---|---|
| `-y`, `--yes` | Never ask, use options and defaults |
| `--pm <bun\|pnpm\|npm\|yarn>` | Package manager. Default: the one the project uses, else the first installed of bun, pnpm, npm, yarn |
| `-h`, `--help` | Help. `-V`, `--version` prints the version |

## foam new

Creates an app for Android and web in a new folder: Expo's default template with Expo Router and TypeScript, a development build, oxlint and oxfmt, Expo's faster opt-in tooling, foam itself as a dev dependency, a `README.md` with the commands for the chosen package manager, Git with a first commit, and this guide in `AGENTS.md`, which `CLAUDE.md` points to. Takes a few minutes, mostly downloads. It ends with the next steps. `foam init` does the same.

```sh
foam new my-app --package com.company.myapp --add nativewind,skia --ci=false --yes
```

| Option | What it does | Default |
|---|---|---|
| `[NAME]` | Folder to create, a path or `.` for the current one. It has to be empty. The last part becomes the app name | `my-app` |
| `--package <ID>` | Android package id. It cannot change after the first Play Store upload, so ask the user or choose with care | `com.<user>.<name>` |
| `--add <NAMES>` | Libraries, separated by commas, or `none`. The same names as `foam add` | none |
| `--ci[=true\|false]` | Also write the GitHub workflow, with the defaults of `foam ci`. For other answers use `--ci=false` here and run `foam ci` with options afterwards | false |
| `--sdk <N>` | Expo SDK to use, for example `59` while that is a beta | newest stable |
| `--defender-exclusion[=true\|false]` | Windows only: Defender no longer scans the project's folder, which makes installs, builds and first starts faster. Windows shows a prompt that a person has to confirm, and downloaded packages in there are not checked either, so pass it only when the user asked for it | false |

Screens are files in `src/app`. The scripts are `android`, `web`, `web:export`, `typecheck`, `lint` and `format`. Run `typecheck` and `lint` after changing code. Never run `expo lint`, it installs ESLint.

## foam add

Installs libraries at versions that fit the Expo SDK, with everything they need, and finishes their setup: config plugins, Metro and CSS files, providers in the root layout, web support, permissions. Running it again is safe. `foam install` and `foam i` do the same.

```sh
foam add nativewind mmkv dayjs @scope/pkg@1.2.3 --yes
```

`[LIBS]...` takes names from this list or any other npm package. Without a name it fails, because there is nobody to ask. A misspelled name also fails, installs nothing and names the right one. When you do want the npm package with exactly that name, write `npm:NAME`, for example `npm:svgo`.

| Name | What it is |
|---|---|
| `nativewind` | Tailwind CSS 4 classes, NativeWind v5. Use it for "Tailwind" unless the user names another one |
| `uniwind` | Tailwind CSS 4 classes without Babel |
| `heroui-native` | Components on top of Uniwind. Not recommended on web by its authors |
| `unistyles` | StyleSheet with themes and variants |
| `reanimated` | Animations on the UI thread |
| `gesture-handler` | Native touch gestures |
| `bottom-sheet` | `@gorhom/bottom-sheet` |
| `keyboard-controller` | Keyboard animations and views that avoid it |
| `skia` | 2D graphics |
| `svg` | SVG elements |
| `lucide` | Icons. Import them one by one: `lucide-react-native/icons/camera` |
| `lottie` | After Effects animations |
| `flash-list` | Fast lists |
| `mmkv` | Fast key-value storage |
| `sqlite` | `expo-sqlite` |
| `drizzle` | Typed SQL on `expo-sqlite`, with migrations |
| `zustand` | Small state store |
| `tanstack-query` | Server state and caching |
| `vision-camera` | Camera with frame processing |
| `maps` | `react-native-maps`. Android needs a Google Maps key |
| `notifications` | `expo-notifications`. Push needs the user's `google-services.json` |
| `sentry` | Crash reporting. Needs a DSN, and a token for release builds |
| `firebase` | React Native Firebase. Android does not build without the user's `google-services.json` |
| `purchases` | RevenueCat in-app purchases. Needs an API key |

Choose one of `nativewind`, `uniwind` and `unistyles`, foam refuses to mix them. When a library contains native code, foam says so: the next `foam build` then rebuilds the native app. So does `foam dev` when Expo Go lacks the library, such as MMKV, Unistyles, Vision Camera or Firebase.

## foam dev

Starts the dev server and opens the app in Expo Go, on a connected Android device or through a QR code. When a library has native code that Expo Go lacks, or with `--build`, it builds and installs a debug build of the app instead. That takes minutes the first time and seconds when nothing native changed.

```sh
foam dev --web --yes       # browser
foam dev --yes             # Expo Go on the first connected device, else a QR code
foam dev --server --yes    # only the server and its QR code
```

| Option | What it does |
|---|---|
| `--web` | Open the app in the browser |
| `--device <SERIAL>` | Use this device, with its serial from `adb devices` |
| `--build` | Use a debug build of the app instead of Expo Go |
| `--go` | Use Expo Go even when foam finds a library that it lacks. Screens that use the library crash there |
| `--server` | Only start the server and show its QR code. With `--build` that code opens a debug build that is already on the phone |
| `--port <PORT>` | Port of the server. Default: the first free one from 8081 |
| `--clear` | Empty the Metro cache first. All projects share it, in `~/.foam/metro` |

It runs until it is stopped, so start it in the background. It is ready when it prints `✓ Bundle ready in ...`. A line with `✗` before that means the code does not bundle, with the reason above it. The web app is at `http://localhost:8081`, or at the port foam prints. foam does not start emulators, so start one first if the user wants one.

If foam warns that Windows Firewall blocks Node.js, phones cannot load the app over Wi-Fi. Allowing it needs a person: ask the user to run `foam dev` in a terminal and confirm the prompt.

To stop it, end the foam process. On Windows end everything it started as well: `taskkill /T /F /PID <pid>`.

## foam build

Builds an Android app from the current code and puts it in `dist/android`. The first build takes as long as Gradle does, often 10 to 30 minutes, so run it in the background or with a long timeout. Later builds reuse everything that did not change: about a minute when only JavaScript changed.

```sh
foam build apk --yes                       # release APK
foam build apk aab --yes                   # both
foam build apk debug --abi x86_64 --yes    # debug build for an emulator
foam build apk --yes -- --info -PmyFlag=1  # everything after -- goes to Gradle
```

| Option | What it does | Default |
|---|---|---|
| `[WHAT]...` | `apk`, `aab`, `release`, `debug` in any order. A debug build has no JavaScript inside and needs `foam dev` | `apk release` |
| `--abi <ABI>` | CPU types, separated by commas: `arm64-v8a`, `armeabi-v7a`, `x86`, `x86_64`. Fewer is faster | `arm64-v8a,armeabi-v7a` |
| `-o`, `--out <DIR>` | Folder for the result | `dist/android` |
| `--no-cache` | Plain Gradle without foam's caches. For when a build looks wrong | off |
| `--ci` | Log and limits for GitHub Actions. `foam ci` uses it | off |
| `-- <ARGS>` | Arguments for Gradle. It then always runs, even when nothing native changed | none |

The path of each file is printed after a `✓`. foam creates `android/` itself, and projects made with `foam new` ignore it in Git. Change the app config or add a config plugin instead of editing `android/`. An `android/` folder that is committed belongs to the user, foam leaves it alone.

### Signing

Without a key foam signs with the debug key: fine for testing, rejected by the Play Store. For an upload key the user sets `ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and, if it differs, `ANDROID_KEY_PASSWORD` in their own shell, or has Expo's `credentials.json` in the project. Do not read those values or repeat them.

## foam ci

Writes a GitHub Actions workflow to `.github/workflows` at the root of the repository. It runs `foam build` on pushes and pull requests and keeps the caches between runs. It never creates secrets, commits or pushes.

```sh
foam ci --build both --to artifacts --signing release --cache yes --branch main --yes
```

| Option | What it does | Default |
|---|---|---|
| `--build <apk\|aab\|both>` | What to build | `apk` |
| `--to <none\|artifacts\|s3>` | Where the result goes: nowhere, the page of the run, or a bucket | `artifacts` |
| `--s3 <URL>` | Bucket for `--to s3`: `https://ENDPOINT/BUCKET/FOLDER`, or `s3://BUCKET/FOLDER` on AWS | |
| `--cache <yes\|no>` | Keep compiled C++ and libraries between runs | `yes` |
| `--signing <release\|debug>` | The user's own key, or the debug key | `debug` for `apk`, else `release` |
| `--branch <BRANCH>` | Build pushes to this branch | the default branch |
| `--force` | Replace a workflow that was edited by hand | off |

It ends with the list of secrets the workflow needs and the `gh secret set` commands for them. The user has to run those, because they ask for passwords. After that, commit and push `.github`.

## foam doctor

Checks the project and the computer: JDK and Android SDK, versions that do not fit the SDK, duplicate packages, several lockfiles, the Babel config, imports that load whole libraries, and settings that slow builds down. Exits with 1 while problems remain.

| Option | What it does |
|---|---|
| `--fix` | Fix what can be fixed safely. Commit first, so that the changes are easy to review |

## foam upgrade

Updates what foam supports: the Expo SDK one version at a time with every package that follows it (Reanimated, Gesture Handler, Skia and others), the libraries `foam add` knows (NativeWind, MMKV, Zustand and others), and the tooling (the project's own foam, oxlint, oxfmt, the generated workflow). Then it runs the doctor.

```sh
foam upgrade --dry-run --yes    # what would change, from which version to which
foam upgrade --yes              # do it
```

| Option | What it does |
|---|---|
| `--sdk [N]` | Only the Expo SDK, to version N if given, else to the newest stable one |
| `--libs` | Only the libraries |
| `--tools` | Only the project's own foam, oxlint, oxfmt and the generated workflow |
| `--dry-run` | Show the changes without making them |
| `--no-warn` | Go on although there are uncommitted changes, or no Git repository to undo the upgrade with |

`--sdk`, `--libs` and `--tools` can be combined. Without them everything is updated. A new major version of a library can break the app's code, so foam only mentions it. `foam add <name>@<version>` installs it.

With uncommitted changes foam warns and asks whether to go on. With `--yes` or without a terminal it stops there instead, because an upgrade would mix with the user's work. Commit first. Use `--no-warn` only when the user agreed.

Afterwards read the breaking changes it links to, then run `typecheck`, `lint` and a build.

## When something fails

- **A build fails:** read `~/.foam/last.log` from the end and look for `error:` or `What went wrong`. Then run `foam doctor --yes`.
- **A build works but the app is wrong:** `foam build apk --no-cache --yes`. If that one is right, the cache is at fault: delete `~/.foam/cache` and report it.
- **pnpm says it ignored build scripts:** every later install fails until somebody decides about them, for example after `foam add firebase`. foam says so when it happens. The user runs `pnpm approve-builds`, which asks questions.
- **Bundling stops with exit code 5 on Windows** in a project with NativeWind or Uniwind: this happens now and then, also without foam. Run the same command again.
- **Windows and "Filename longer than 260 characters":** move the project to a short folder such as `C:\dev\app`.
- **Port in use:** another dev server is running. Stop it, or pass `--port`.
- **`foam ci` says the workflow was edited:** show the user the difference before you use `--force`.

`FOAM_HOME` moves foam's own folder (default `~/.foam`, with caches and logs), `FOAM_CACHE` only the cache, `FOAM_CACHE_MB` limits its size. Deleting that folder is always safe.
