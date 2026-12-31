import globals from "globals";

const copyAttributes = new Set([
  "alt", "aria-description", "aria-label", "aria-placeholder", "aria-roledescription",
  "aria-valuetext", "label", "placeholder", "title",
]);
const hasWords = (text) => typeof text === "string" && /[\p{L}\p{N}]/u.test(text);

function hasLiteralCopy(node) {
  switch (node?.type) {
    case "JSXText":
    case "Literal": return hasWords(node.value);
    case "TemplateLiteral": return node.quasis.some(({ value }) => hasWords(value.cooked));
    case "ConditionalExpression": return hasLiteralCopy(node.consequent) || hasLiteralCopy(node.alternate);
    case "LogicalExpression": return hasLiteralCopy(node.right) || (node.operator !== "&&" && hasLiteralCopy(node.left));
    case "ArrayExpression": return node.elements.some(hasLiteralCopy);
    default: return false;
  }
}

const fluentCopy = {
  create(context) {
    const check = (node, text = node) => {
      if (hasLiteralCopy(text)) context.report({ node, message: "Put this interface text in a Fluent catalog." });
    };
    return {
      JSXText: (node) => check(node),
      JSXExpressionContainer(node) {
        if (node.parent.type !== "JSXAttribute") check(node, node.expression);
      },
      JSXAttribute(node) {
        if (copyAttributes.has(node.name.name)) check(node, node.value?.expression ?? node.value);
      },
    };
  },
};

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
    files: ["src/**/*.{js,jsx}"],
    plugins: { console: { rules: { "fluent-copy": fluentCopy } } },
    rules: { "console/fluent-copy": "error" },
  },
  {
    files: ["*.config.js", "scripts/*.js", "test/*.test.js", "test/assistive/**/*.js"],
    languageOptions: { globals: globals.node },
  },
];
