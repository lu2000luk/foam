# {{name}}

An [Expo](https://docs.expo.dev) app for Android and web, made with [foam](https://github.com/oxums/foam).

## Start

You need [Node.js](https://nodejs.org) and {{pm}}. Android also needs [Android Studio](https://developer.android.com/studio), and `{{foam}} doctor` tells you what is missing.

```sh
# Install the packages, foam is one of them
{{pm}} install

# Run the app in Expo Go on a phone, or in the browser
{{foam}} dev
```

The screens are the files in `src/app`.

## Commands

| Command | What it does |
| --- | --- |
| `{{foam}} add <library>` | Install a library and set it up |
| `{{foam}} dev --web` | Run the app in the browser |
| `{{foam}} dev --build` | Run a debug build of the app instead of Expo Go |
| `{{foam}} build apk` | Build a file to install on a phone |
| `{{foam}} build aab` | Build a file for the Play Store |
| `{{foam}} doctor` | Find setup problems |
| `{{foam}} upgrade` | Update Expo, the libraries and foam |
| `{{pm}} run typecheck` | Check the types |
| `{{pm}} run lint` | Look for mistakes in the code |
| `{{pm}} run format` | Format the code |
| `{{pm}} run reset-project` | Move the example screens away and start with an empty app |
