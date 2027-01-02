import jsxA11y from "eslint-plugin-jsx-a11y";
import reactHooks from "eslint-plugin-react-hooks";
import globals from "globals";
import tseslint from "typescript-eslint";

const SOCKET_RULE = { selector: "NewExpression[callee.name='WebSocket']", message: "Open sockets only through lib/ws; subscribe with useTopic." };
const UUID_RULE = {
	selector: "MemberExpression[property.name='randomUUID']",
	message: "crypto.randomUUID is missing on plain HTTP; use randomUuid from @/lib/uuid.",
};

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
			"no-restricted-syntax": ["error", SOCKET_RULE, UUID_RULE],
		},
	},
	// Tests run in Node, which always has randomUUID
	{ files: ["src/**/*.test.{ts,tsx}", "src/test/**"], rules: { "no-restricted-syntax": ["error", SOCKET_RULE] } },
	{ files: ["src/lib/ws/**/*.{ts,tsx}"], rules: { "no-restricted-syntax": ["error", UUID_RULE] } },
	{ files: ["src/lib/ws/**/*.test.{ts,tsx}"], rules: { "no-restricted-syntax": "off" } },
);
