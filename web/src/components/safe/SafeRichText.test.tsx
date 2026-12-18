import { render } from "@testing-library/react";
import { SafeRichText, sanitizeRichText } from "./SafeRichText";

describe("SafeRichText", () => {
	it("strips images and event handlers", () => {
		const { container } = render(<SafeRichText source="<img src=x onerror=alert(1)>hello" format="html" profile="banner" />);
		expect(container.querySelector("img")).toBeNull();
		expect(container.innerHTML).not.toContain("onerror");
		expect(container).toHaveTextContent("hello");
	});

	it("drops javascript links but keeps the text", () => {
		const { container } = render(<SafeRichText source='<a href="javascript:alert(1)">click</a>' format="html" profile="banner" />);
		expect(container.querySelector("a")?.getAttribute("href")).toBeNull();
		expect(container.innerHTML).not.toContain("javascript:");
		expect(container).toHaveTextContent("click");
	});

	it("keeps https and mailto links and forces target and rel", () => {
		const html = sanitizeRichText("[docs](https://example.com/a) [mail](mailto:a@example.com)", "banner", "markdown");
		const doc = new DOMParser().parseFromString(html, "text/html");
		const links = [...doc.querySelectorAll("a")];
		expect(links.map((link) => link.getAttribute("href"))).toEqual(["https://example.com/a", "mailto:a@example.com"]);
		for (const link of links) {
			expect(link.getAttribute("target")).toBe("_blank");
			expect(link.getAttribute("rel")).toBe("noopener noreferrer");
		}
	});

	it.each(["http://example.com", "data:text/html,x", "/relative", "ftp://example.com", "vbscript:x"])("drops the %s scheme", (href) => {
		expect(sanitizeRichText(`<a href="${href}" target="_self">x</a>`, "banner", "html")).not.toContain("href=");
	});

	it("limits tags to the named profile", () => {
		const markdown = "# Title\n\n- one\n- two\n\n**bold** and `code`";
		expect(sanitizeRichText(markdown, "banner", "markdown")).not.toMatch(/<(h1|ul|li)/);
		expect(sanitizeRichText(markdown, "store-description", "markdown")).toMatch(/<h1>Title<\/h1>[\s\S]*<ul>[\s\S]*<li>one<\/li>/);
		expect(sanitizeRichText("<script>alert(1)</script><iframe src='https://x'></iframe><b style='x'>b</b>", "store-description", "html")).toBe("<b>b</b>");
	});
});
