import { useQuery } from "@tanstack/react-query";
import { Alert } from "@/components/ui";
import { queryKeys } from "@/lib/api/keys";
import { authApi, blocksSignIn } from "./api";

/**
 * Says what to configure when the server cannot work with the address in the address bar: changes and live updates are
 * refused from it, or the browser drops the session cookie there.
 */
export function AddressHint() {
	// The routes ask for the status before they show a page; a failed answer must not be asked for again from here
	const { data } = useQuery({
		queryKey: queryKeys.auth.setup(),
		queryFn: () => authApi.setupStatus(),
		retry: false,
		retryOnMount: false,
		refetchOnMount: false,
		refetchOnWindowFocus: false,
		staleTime: Number.POSITIVE_INFINITY,
	});
	// `isSecureContext` is missing outside browsers, which must not count as insecure
	if (!data || !blocksSignIn(data, window.isSecureContext !== false)) {
		return null;
	}
	return (
		<Alert tone="warning" title="Signing in does not work at this address">
			In the server configuration, set <code>http.public_url</code> to <code>{window.location.origin}</code> and restart the server, or open Gameweaver at
			the address that is already set there.
		</Alert>
	);
}
