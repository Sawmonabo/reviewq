import js from "@eslint/js";
import { defineConfig, globalIgnores } from "eslint/config";
import reactHooks from "eslint-plugin-react-hooks";
import { reactRefresh } from "eslint-plugin-react-refresh";
import globals from "globals";
import tseslint from "typescript-eslint";

export default defineConfig(
  globalIgnores(["dist/**", "test-results/**", "playwright-report/**"]),
  {
    files: ["*.mjs", "tests/**/*.mjs"],
    extends: [js.configs.recommended],
    languageOptions: { globals: globals.node },
  },
  {
    files: ["tests/**/*.ts"],
    extends: [js.configs.recommended, tseslint.configs.recommendedTypeChecked],
    languageOptions: {
      globals: globals.node,
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
  },
  {
    files: ["src/**/*.{ts,tsx}"],
    ignores: ["src/api/generated/**"],
    extends: [
      js.configs.recommended,
      tseslint.configs.recommendedTypeChecked,
      reactHooks.configs.flat.recommended,
    ],
    plugins: { "react-refresh": reactRefresh.plugin },
    languageOptions: {
      globals: globals.browser,
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
    rules: {
      "@typescript-eslint/consistent-type-imports": "error",
      "@typescript-eslint/naming-convention": [
        "error",
        { selector: "typeLike", format: ["PascalCase"] },
      ],
      // Functions are left alone: a component comes first and its helpers sit below it.
      "@typescript-eslint/no-use-before-define": [
        "error",
        { functions: false, classes: true, variables: true, typedefs: true },
      ],
      "no-restricted-syntax": [
        "error",
        {
          selector: "Identifier[name=/(gitlab|jira|codex|claude)/i]",
          message: "Read a provider's name from providers().",
        },
        {
          selector: "Literal[raw=/(gitlab|jira|codex|claude)/i]",
          message: "Read a provider's name from providers().",
        },
        {
          selector: "TemplateElement[value.raw=/(gitlab|jira|codex|claude)/i]",
          message: "Read a provider's name from providers().",
        },
        {
          selector: "JSXText[value=/(gitlab|jira|codex|claude)/i]",
          message: "Read a provider's name from providers().",
        },
      ],
      "no-restricted-imports": [
        "error",
        {
          patterns: [
            {
              group: [
                "**/utils",
                "**/helpers",
                "**/constants",
                "**/enums",
                "**/types",
                "**/index",
                "**/common",
              ],
              message: "Name the file for what it holds.",
            },
          ],
        },
      ],
      "react-refresh/only-export-components": "error",
    },
  },
  {
    // Every TypeScript file is parsed, so the line limit below reaches the generated modules too.
    files: ["**/*.{ts,tsx}"],
    languageOptions: { parser: tseslint.parser },
  },
  {
    // Every file stays at or below 900 lines, comments and blank lines included.
    files: ["**/*.{js,mjs,ts,tsx}"],
    rules: { "max-lines": ["error", { max: 900, skipBlankLines: false, skipComments: false }] },
  },
);
