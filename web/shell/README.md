# Shared web tooling

This directory keeps the Vite application configuration.
The package is named `@wamn/vite` and contains no UI components or application shell.

[`vite.ts`](vite.ts) is the package entry `@wamn/vite`, and it holds the Vite policy of every Solid application.
`solidApplication` supplies the Solid compiler, the browser resolution with one copy of Solid, the Solid version test and the test environment.

[`bundle.ts`](bundle.ts), the entry `@wamn/vite/bundle`, provides the bundle validation that the platform UI test uses.
It builds an application and makes sure that Node parses every emitted script.

Each application declares the workspace packages that it imports, and imports each one through its package entry.
The [platform UI](../../apps/platform_ui/README.md) owns the shared application shell.

Install dependencies with `pnpm install` at the repository root.
To compile the Vite helper, run:

```bash
pnpm --dir web/shell lint
```
