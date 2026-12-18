import * as RadixToast from "@radix-ui/react-toast";
import { type ReactNode, useCallback, useMemo, useState } from "react";
import { MdCheckCircle, MdClose, MdError, MdInfo, MdWarning } from "react-icons/md";
import { IconButton } from "./Button";
import { CopyButton } from "./CopyButton";
import classes from "./Toaster.module.css";
import { type ToastApi, ToastContext, type ToastOptions, type ToastTone } from "./toastContext";

export const SUCCESS_TOAST_MS = 6000;

interface ActiveToast extends ToastOptions {
	id: number;
	tone: ToastTone;
}

const TONE_ICONS = { success: MdCheckCircle, info: MdInfo, warning: MdWarning, error: MdError } as const;

/** Provides `useToast` and renders the notification region; Radix pauses the timer on hover and focus. */
export function Toaster({ children }: { children: ReactNode }) {
	const [toasts, setToasts] = useState<ActiveToast[]>([]);

	const toast = useCallback((options: ToastOptions) => {
		setToasts((current) => [...current, { ...options, id: (current.at(-1)?.id ?? 0) + 1, tone: options.tone ?? "info" }]);
	}, []);

	const api = useMemo<ToastApi>(() => ({ toast }), [toast]);

	return (
		<ToastContext.Provider value={api}>
			<RadixToast.Provider swipeDirection="right">
				{children}
				{toasts.map((item) => {
					const Icon = TONE_ICONS[item.tone];
					const persistent = item.tone === "error";
					return (
						<RadixToast.Root
							key={item.id}
							className={`${classes.toast} ${classes[item.tone]}`}
							type={persistent ? "foreground" : "background"}
							duration={persistent ? Number.POSITIVE_INFINITY : SUCCESS_TOAST_MS}
							onOpenChange={(open) => {
								if (!open) {
									setToasts((current) => current.filter((entry) => entry.id !== item.id));
								}
							}}
						>
							<Icon aria-hidden="true" className={classes.icon} />
							<div className={classes.text}>
								<RadixToast.Title className={classes.title}>{item.title}</RadixToast.Title>
								{item.description ? <RadixToast.Description className={classes.description}>{item.description}</RadixToast.Description> : null}
							</div>
							{item.copyText ? <CopyButton text={item.copyText} label="Copy request id" /> : null}
							<RadixToast.Close asChild>
								<IconButton label="Dismiss notification" intent="secondary">
									<MdClose />
								</IconButton>
							</RadixToast.Close>
						</RadixToast.Root>
					);
				})}
				{/* Radix wraps an empty viewport in a div with an inline pointer-events style, which the CSP-clean markup rule forbids */}
				{toasts.length > 0 ? <RadixToast.Viewport className={classes.viewport} label="Notifications ({hotkey})" /> : null}
			</RadixToast.Provider>
		</ToastContext.Provider>
	);
}
