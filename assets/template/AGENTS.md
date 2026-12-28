
## Tooling in this project

- Before you declare a task done, run the `typecheck`, `lint` and `format` scripts from package.json. They use TypeScript, oxlint and oxfmt. Never run `expo lint` or `agent-cli lint`: they install ESLint.
- The app runs in a development build, not in Expo Go. Adding a library with native code needs a new build.
- `web.output` in app.json is `static`, so the exported site needs no server. API routes and server rendering need `server`.
