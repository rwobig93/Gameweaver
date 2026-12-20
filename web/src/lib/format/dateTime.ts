export type DateInput = string | number | Date;

/**
 * Formats dates and times in the time zone the account chose, or in the browser's zone when none is set.
 * One shared instance keeps every screen on the same zone; the account preferences set it once they load.
 */
export class DateTimeFormatter {
	#zone: string | undefined;

	/** Zone used from now on; `null`, an empty value or a name the browser does not know falls back to the browser's zone. */
	public setTimeZone(zone: string | null | undefined): void {
		this.#zone = zone && DateTimeFormatter.#supported(zone) ? zone : undefined;
	}

	public get timeZone(): string {
		return this.#zone ?? Intl.DateTimeFormat().resolvedOptions().timeZone;
	}

	/** Date and time, for example "12/19/2026, 10:00:00 AM". */
	public dateTime(value: DateInput): string {
		return this.#format(value, (date) => date.toLocaleString(undefined, this.#options()));
	}

	/** Date only. */
	public date(value: DateInput): string {
		return this.#format(value, (date) => date.toLocaleDateString(undefined, this.#options()));
	}

	/** Time only. */
	public time(value: DateInput, options: Intl.DateTimeFormatOptions = {}): string {
		return this.#format(value, (date) => date.toLocaleTimeString(undefined, this.#options(options)));
	}

	/** Date and time with explicit fields, for chart axes and compact labels. */
	public custom(value: DateInput, options: Intl.DateTimeFormatOptions): string {
		return this.#format(value, (date) => date.toLocaleString(undefined, this.#options(options)));
	}

	#options(extra: Intl.DateTimeFormatOptions = {}): Intl.DateTimeFormatOptions {
		return this.#zone ? { ...extra, timeZone: this.#zone } : extra;
	}

	#format(value: DateInput, run: (date: Date) => string): string {
		const date = value instanceof Date ? value : new Date(value);
		return Number.isNaN(date.getTime()) ? String(value) : run(date);
	}

	static #supported(zone: string): boolean {
		try {
			new Intl.DateTimeFormat(undefined, { timeZone: zone });
			return true;
		} catch {
			return false;
		}
	}
}

export const dateTimeFormat = new DateTimeFormatter();

export const formatDateTime = (value: DateInput): string => dateTimeFormat.dateTime(value);
export const formatDate = (value: DateInput): string => dateTimeFormat.date(value);
export const formatTime = (value: DateInput): string => dateTimeFormat.time(value);
