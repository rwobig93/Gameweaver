export interface ItemState {
	/** Id of the section around the item; empty outside one. */
	section: string;
	/** False while the filter hides the item. */
	shown: boolean;
	matched: boolean;
	changed: boolean;
	error: boolean;
}

export interface SectionEntry {
	open: boolean;
	collapsible: boolean;
	/** The section has no items and its own text matches. */
	matched: boolean;
}

function same<T extends object>(a: T | undefined, b: T): boolean {
	return a !== undefined && Object.entries(b).every(([key, value]) => a[key as keyof T] === value);
}

/** What the items and sections of a filtered page report, so the bar, the section badges and the save bar can count. */
export class FilterRegistry {
	#items = new Map<string, ItemState>();
	#sections = new Map<string, SectionEntry>();
	#listeners = new Set<() => void>();

	public subscribe = (listener: () => void): (() => void) => {
		this.#listeners.add(listener);
		return () => this.#listeners.delete(listener);
	};

	public setItem(id: string, state: ItemState): void {
		if (!same(this.#items.get(id), state)) {
			this.#items.set(id, state);
			this._emit();
		}
	}

	public removeItem(id: string): void {
		if (this.#items.delete(id)) {
			this._emit();
		}
	}

	public setSection(id: string, entry: SectionEntry): void {
		if (!same(this.#sections.get(id), entry)) {
			this.#sections.set(id, entry);
			this._emit();
		}
	}

	public removeSection(id: string): void {
		if (this.#sections.delete(id)) {
			this._emit();
		}
	}

	/** Number of fields, and of sections without fields, that match. */
	public matches(): number {
		return this._count((item) => item.matched) + [...this.#sections.values()].filter((section) => section.matched).length;
	}

	public sectionItems(section: string, is: "shown" | "matched" | "changed" | "error"): number {
		return this._count((item) => item.section === section && item[is]);
	}

	/** Changed fields that the filter or a closed section keeps out of sight. */
	public hiddenChanges(): number {
		return this._count((item) => item.changed && (!item.shown || this.#sections.get(item.section)?.open === false));
	}

	public collapsibleIds(): string[] {
		return [...this.#sections].filter(([, section]) => section.collapsible).map(([id]) => id);
	}

	private _count(test: (item: ItemState) => boolean): number {
		return [...this.#items.values()].filter(test).length;
	}

	private _emit(): void {
		for (const listener of this.#listeners) {
			listener();
		}
	}
}
