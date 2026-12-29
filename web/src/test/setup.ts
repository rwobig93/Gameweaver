import "@testing-library/jest-dom/vitest";
import { configure } from "@testing-library/react";

// The default of one second runs out when other builds keep the machine busy; a query still returns at once when it matches
configure({ asyncUtilTimeout: 5_000 });

// jsdom reports every query as matching; tests start from "no preference"
window.matchMedia = (query: string): MediaQueryList =>
	({
		matches: false,
		media: query,
		onchange: null,
		addEventListener: () => undefined,
		removeEventListener: () => undefined,
		addListener: () => undefined,
		removeListener: () => undefined,
		dispatchEvent: () => false,
	}) as MediaQueryList;

// jsdom lacks the pointer, scroll and resize APIs Radix primitives call
Element.prototype.hasPointerCapture ??= () => false;
Element.prototype.setPointerCapture ??= () => undefined;
Element.prototype.releasePointerCapture ??= () => undefined;
Element.prototype.scrollIntoView ??= () => undefined;
globalThis.ResizeObserver ??= class {
	observe(): void {}
	unobserve(): void {}
	disconnect(): void {}
};
window.scrollTo = () => undefined;
