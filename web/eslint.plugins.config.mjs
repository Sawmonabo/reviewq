import js from "@eslint/js";
import globals from "globals";

export default [
  {
    files: ["crates/reviewq-agents/src/providers/claude/plugin/**/*.{js,jsx,mjs,cjs}"],
    ...js.configs.recommended,
    languageOptions: {
      ecmaVersion: "latest",
      sourceType: "module",
      globals: globals.node,
      parserOptions: { ecmaFeatures: { jsx: true } },
    },
  },
];
