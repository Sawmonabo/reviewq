# React and TypeScript conventions

One React browser entry composes the queue, runs, notifications, settings and review drawer. Rust supplies the projections and durable action receipts. Put new code beside its actual caller and keep the initial page small enough to open the queue without downloading rich document views. [Browser experience](specs/browser-experience.md) · [Web rules](../web/AGENTS.md)

## Where code belongs

Paths below are relative to `web/src/`.

| Responsibility | Example | Ownership |
| --- | --- | --- |
| Browser entry, navigation, selection | `main.tsx`, `app/App.tsx`, `app/views/QueueView.tsx` | Mount once. The app confirms one selected run, composes sibling features and owns navigation callbacks. |
| API transport and wire shapes | `api/client.ts`, `api/transcripts.ts`, `api/generated/` | Enforce size and identity, and return typed results and errors. The types in `api/generated/` are written by `make types` from the Rust API types; nobody edits them by hand. |
| Feature behavior | `features/review/ReviewDrawer.tsx`, `features/review/transcript/useTranscript.ts`, `features/review/changes/file-search.ts` | Keep single-feature hooks, ordinary functions, props and styles here. Multiple tabs within review may share a discussion component at their nearest common owner. |
| Shared JSX | `components/markdown/MarkdownContent.tsx` | Used by both review and ticket content. Keep a diagram-only hook beside the component that needs it. |
| Shared React behavior | `hooks/useResource.ts` | Use for shared stateful behavior. Each call has its own state unless connected to a shared owner. |
| Shared plain functions | `lib/view-preferences.ts`, `lib/submit-key.ts` | Functions can use browser APIs. Keep JSX, React hooks and application selection outside this layer. |

Use direct, case-correct imports. Shared layers cannot import screens or features. API does not import presentation. Shared hooks do not import components. Sibling features meet in the app through props and slots. Keep a helper private until a second consumer or a distinct responsibility justifies extraction. A missing directory does not call for a wrapper or empty index. [Enforced import graph](../web/dependency-cruiser.mjs)

## Names and types

- Use PascalCase for types, camelCase for ordinary values and functions, and upper snake case for fixed policy constants with units. Keep function-local values close to first use.
- Match filenames to exports, such as `ReviewDrawer.tsx` and `useTranscript.ts`. Plain modules use kebab-case, such as `file-search.ts`. Reserve `.tsx` for JSX.
- Keep props local to their component. Use `type` for props, unions and derived shapes, `interface` for a capability implemented by interchangeable providers, and `readonly` for inputs. Name events `onSelect` and handlers `handleSelect` where useful. Export only what has a consumer. Use `import type` for types.

For example, represent the state of opening a run with a discriminant, so a component can enable Send only when the service has confirmed the target.

```ts
type Selection =
  | { readonly state: "opening"; readonly requestedRunId: string }
  | { readonly state: "confirmed"; readonly runId: string; readonly leadSessionKey: string };
```

The actual handler captures run, lead, draft and submission ID when the user sends. A late receipt updates that captured target. Retain entered text after failure. Service replies are typed, not checked. Values read back from browser storage and URL parameters are still checked where they are read, such as `savedRequest` for pending launches. [TypeScript narrowing](https://www.typescriptlang.org/docs/handbook/2/narrowing.html) · [React state structure](https://react.dev/learn/choosing-the-state-structure)

## File order

**Where a thing goes.** A thing goes in the file that uses it. When a second file needs it, it moves to the file that owns the concept; when two features need it, it moves into the API types. No file is named for a kind of thing: not `types.ts`, `utils.ts`, `helpers.ts`, `constants.ts`, `enums.ts` or `index.ts` (no re-export files). Types that several files of a feature share go in a file named for what they describe.

**File order.** Imports; types (a union or an `as const` object, never `enum`); constants; the exported component the file is named for; its private helpers. One exported component per file, named after the file; small private helper components may sit below it. Never declare a component inside another component, and declare nothing inside a component that does not depend on its props or state. A file's main type comes first among its types. A type derived from a constant with `typeof` sits below that constant.

**Checked by.** `@typescript-eslint/no-use-before-define` (types and constants above their users; a `function` helper may sit below), `react-refresh/only-export-components`, `react-hooks/static-components`, `no-restricted-imports` (no import of a file named for a kind of thing), and TypeScript's `erasableSyntaxOnly` (no `enum`, no parameter properties). Review checks that the exported component comes first.

**Watch for.** A helper placed below the component is a `function` declaration, or is used only when the component renders, because a `const` is not there yet while the file loads. Import sorting stays off: stylesheet imports set which style wins.

**When.** Apply the order to a file whenever a change touches it, moved or rebuilt.

## Rendering and cleanup

Derive display values in render. Keep selection, draft, scroll and expansion bookmarks and durable service state distinct. Key rows by stable provider, run and item identity. Pass `AbortSignal` to reads and check captured selection generation after each await. Clean up subscriptions, observers, listeners, portals and retained bodies on navigation. Use effects to synchronize with browser APIs or the service. Lazy-load rich Markdown, diagrams and feature bodies through their actual callers. [React effects](https://react.dev/learn/synchronizing-with-effects) · [Dependency decisions](dependency-decisions.md)

Let the TypeScript patch renderer own each loaded file’s code text and thread mount points. Keep the nearby file bodies in one measured scroll pane. Render discussion children through React portals. Keep those text nodes in place for same-revision updates. Use one measured outer transcript list. Preserve the reader's selection, focus and anchor while earlier content arrives. Provide explicit previous/next and prompt jumps for material outside the mounted window. Use semantic controls, label asynchronous status and return focus to the invoking control. [Browser ownership and budgets](specs/browser-experience.md#documents-and-retained-memory)

## Checks

Run `make web-install` to install the checked-in pnpm lock. `make web-check` runs strict TypeScript for source and tests, type-aware ESLint and React Hooks rules, dependency-cruiser, Knip, Prettier and the report layout test. The config enforces PascalCase type names, type-only imports and at most 900 lines in every file, generated modules included. Knip checks production reachability from `src/main.tsx`, with the generated modules' files, exports and types excepted. Intentional external entries need an actual build consumer. Naming, filename spelling, file order, DOM ownership and keyboard behavior also need review. [Web scripts](../web/package.json) · [TypeScript settings](../web/tsconfig.json) · [Lint](../web/eslint.config.mjs) · [Knip](../web/knip.json)

Run `make web-build` for the production bundle and `make web-test` for browser tests. Inspect changes in a populated wide, narrow and phone view. For a reading interaction, check focus, Find, selection and scroll during actual background updates. For composer and navigation changes, check retained drafts and read back delivery in the intended run. Add a case only for a concrete uncovered regression. [Acceptance criteria](specs/acceptance.md)
