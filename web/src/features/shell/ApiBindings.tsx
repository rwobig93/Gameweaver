import { useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { useToast } from "@/components/ui";
import { apiTransport } from "@/lib/api/client";
import { ApiError, ErrorCodes } from "@/lib/api/errors";
import { mutationErrors } from "@/lib/api/queryClient";
import { MFA_CHALLENGE_PATH, MFA_ENROLL_PATH } from "./authPaths";
import { reauthPrompt } from "./reauth";
import { cleanReturnTo } from "./returnTo";
import { sessionClient } from "./session";
import { stepUpPrompt } from "./stepUp";

/** Pages that read the session themselves and pick the next page, so the global 403 rules stay out of their way. */
const SELF_ROUTED_PATHS = ["/login/sso"];

const REDIRECTED_CODES: string[] = [ErrorCodes.mfaRequired, ErrorCodes.mfaEnrollmentRequired];

/** Connects the API transport's global rules (sign-in redirect, MFA routing, step-up prompt) and the mutation error toast to the router and the toaster. */
export function ApiBindings() {
	const router = useRouter();
	const { toast } = useToast();

	useEffect(() => {
		const returnTo = (): string => cleanReturnTo((router.latestLocation ?? router.state.location).href);
		const goto = (path: string): void => {
			const current = router.state.location.pathname;
			if (current !== path && !SELF_ROUTED_PATHS.includes(current)) {
				router.history.push(`${path}?return_to=${encodeURIComponent(returnTo())}`);
			}
		};
		apiTransport.configure({
			unauthorized: (path) => {
				if (path === "/api/v1/session" || path.startsWith("/api/v1/auth/")) {
					return;
				}
				sessionClient.invalidate();
				if (router.state.location.pathname !== "/login") {
					void router.navigate({ to: "/login", search: { return_to: returnTo() } });
				}
			},
			mfaRequired: () => goto(MFA_CHALLENGE_PATH),
			enrollmentRequired: () => goto(MFA_ENROLL_PATH),
			stepUp: stepUpPrompt.request,
			reauth: reauthPrompt.request,
		});
		mutationErrors.reporter = (error) => {
			if (error instanceof ApiError) {
				if (error.status === 401 || REDIRECTED_CODES.includes(error.code)) {
					return;
				}
				toast({
					tone: "error",
					title: error.message,
					...(error.requestId ? { description: `Request id: ${error.requestId}`, copyText: error.requestId } : {}),
				});
				return;
			}
			toast({ tone: "error", title: "Could not reach the server" });
		};
		return () => {
			apiTransport.configure({});
			mutationErrors.reporter = null;
		};
	}, [router, toast]);

	return null;
}
