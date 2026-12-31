import globals from "globals";

export default [
  { ignores: [".work/**", "dist/**", "src/generated/**", "test-results/**", "playwright-report/**"] },
  {
    files: ["**/*.{js,jsx}"],
    languageOptions: { parserOptions: { ecmaFeatures: { jsx: true } } },
    rules: {
      "no-constant-binary-expression": "error",
      "no-dupe-keys": "error",
      "no-undef": "error",
      "no-unreachable": "error",
    },
  },
  {
    files: ["src/**/*.{js,jsx}", "test/browser/**/*.js"],
    languageOptions: { globals: globals.browser },
  },
  {
    files: ["*.config.js", "scripts/*.js", "test/*.test.js", "test/assistive/**/*.js"],
    languageOptions: { globals: globals.node },
  },
];
