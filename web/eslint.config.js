import jsxA11y from "eslint-plugin-jsx-a11y";
import reactHooks from "eslint-plugin-react-hooks";
import globals from "globals";
import tseslint from "typescript-eslint";

// Biome owns general linting; ESLint only runs the rules Biome lacks (hooks, a11y).
export default tseslint.config(
	{ ignores: ["src/lib/protocol/gen", "src/routeTree.gen.ts"] },
	{
		files: ["src/**/*.{ts,tsx}"],
		languageOptions: {
			parser: tseslint.parser,
			globals: globals.browser,
		},
		plugins: { "react-hooks": reactHooks, "jsx-a11y": jsxA11y },
		rules: {
			...reactHooks.configs.recommended.rules,
			...jsxA11y.flatConfigs.recommended.rules,
			"no-restricted-syntax": [
				"error",
				{ selector: "NewExpression[callee.name='WebSocket']", message: "Open sockets only through lib/ws; subscribe with useTopic." },
			],
		},
	},
	{ files: ["src/lib/ws/**/*.{ts,tsx}"], rules: { "no-restricted-syntax": "off" } },
);
