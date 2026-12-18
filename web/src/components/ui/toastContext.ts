import { createContext, useContext } from "react";

export type ToastTone = "success" | "info" | "warning" | "error";

export interface ToastOptions {
	title: string;
	description?: string;
	tone?: ToastTone;
	/** Text offered behind a copy button, for example a request id to quote to an admin. */
	copyText?: string;
}

export interface ToastApi {
	toast: (options: ToastOptions) => void;
}

export const ToastContext = createContext<ToastApi | null>(null);

export function useToast(): ToastApi {
	const api = useContext(ToastContext);
	if (!api) {
		throw new Error("useToast must be used inside <Toaster>");
	}
	return api;
}
