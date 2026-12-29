
## Tooling in this project

- Before you declare a task done, run the `typecheck`, `lint` and `format` scripts from package.json. They use TypeScript, oxlint and oxfmt. Never run `expo lint` or `agent-cli lint`: they install ESLint.
- `foam dev` runs the app in Expo Go. When a library has native code that Expo Go lacks, foam uses a debug build of the app instead, which takes minutes the first time.
- `web.output` in app.json is `static`, so the exported site needs no server. API routes and server rendering need `server`.
