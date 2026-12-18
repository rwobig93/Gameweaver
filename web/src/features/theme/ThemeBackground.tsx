/** Decorative dot-matrix background; fixed behind the page, hidden from assistive technology and inert to pointers. */
export function ThemeBackground() {
	return <div className="background-perlin-noise" aria-hidden="true" />;
}
