# Web rules

- Follow the [React and TypeScript conventions](../docs/react-typescript-conventions.md) for module ownership, names, types and rendering.
- Keep layout, styling, and interaction behavior consistent. When changing one to fix a bug or usability issue, identify the problem the change solves.
- Put navigation views in `src/app/views/`, API access in `src/api/`, and feature-specific code beside its consumer. Use `src/components/`, `src/hooks/`, and `src/lib/` for components, hooks, and plain functions shared across features. Follow the [import rules](dependency-cruiser.mjs).
- Match component and view filenames to their PascalCase exports, such as `ReviewDrawer.tsx`. Match custom hook filenames to their camelCase exports, such as `useTranscript.ts`. Use kebab-case for plain modules, such as `submit-key.ts`.
- Inspect visual changes in a populated view.
- Run automated browser checks headlessly against the Vite server `playwright.config.mjs` starts. Keep the user’s browser and installed ReviewQ out of them.
- Preserve scroll position and text selection when live content arrives while reading. Verify keyboard focus, draft retention, and delivery to the selected run when changing navigation or the composer.
- Name no provider in `src/`. Take names, marks, texts and capabilities from the provider lists the page is served with (`providers()` in `src/api/providers.ts`), and fill text that needs a name from a template.
- Name a file for what it holds; never `types.ts`, `utils.ts`, `helpers.ts`, `constants.ts`, `enums.ts` or `index.ts`.
- Order every file: imports; types (a union or an `as const` object, never `enum`); constants; the exported component the file is named for; its private helpers. One exported component per file; never declare a component inside another.
- A helper below the component is a `function` declaration, or is used only while the component renders. Keep import order as written: stylesheet imports set which style wins.
- ESLint checks the order (`@typescript-eslint/no-use-before-define`: types and constants above their users), that a component file exports only components (`react-refresh/only-export-components`), a component declared inside another (`react-hooks/static-components`) and an import of a file named for a kind of thing (`no-restricted-imports`). TypeScript's `erasableSyntaxOnly` refuses `enum` and parameter properties. Review checks that the exported component comes first.
- Apply the order to every file you touch, in the same change.
- Do not edit the type modules in `src/api/generated/`; run `make types`. Run `make web-check` for static checks (it also lints the Claude Code plugin's scripts), `make web-build` for the production bundle, and `make web-test` for browser tests.
