import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type Session, sessionClient } from "@/features/shell/session";
import { queryKeys } from "@/lib/api/keys";
import { Banner } from "./Banner";
import type { BannerLevel } from "./bannerValue";

const FRESH_MS = 30_000;

/** The session as the shell shows it, refreshed when settings change so banners follow without a reload. */
function useLiveSession(initial: Session): Session {
	const query = useQuery({
		queryKey: queryKeys.session.all(),
		queryFn: async () => (await sessionClient.load()) ?? initial,
		initialData: initial,
		staleTime: FRESH_MS,
		retry: false,
	});
	return query.data;
}

function configured(banner: { enabled: boolean; level: string; markdown: string } | null | undefined, label: string, key: string) {
	if (!banner) {
		return null;
	}
	const level: BannerLevel = banner.level === "warning" || banner.level === "error" ? banner.level : "info";
	return <Banner label={label} level={level} markdown={banner.markdown} dismissKey={key} />;
}

/** Notices for admins and the configured top banner, shown above the page content. */
export function TopBanners({ session }: { session: Session }) {
	const live = useLiveSession(session);
	return (
		<>
			{live.setup.smtp_required ? (
				<Banner label="Email setup" level="warning">
					Email is not set up - invitations and password reset are disabled. <Link to="/admin/email">Set up email</Link>
				</Banner>
			) : null}
			{live.setup.proxy_misconfigured ? (
				<Banner label="Reverse proxy" level="warning">
					A request carried forwarding headers from an address that is not a trusted proxy, so client addresses are probably wrong. The reverse proxy
					address is likely missing from <code>trusted_proxies</code>. See <code>docs/user/reverse-proxy.md</code>.
				</Banner>
			) : null}
			{configured(live.banners.top, "Announcement", "top")}
		</>
	);
}

/** The configured bottom banner, shown below the page content. */
export function BottomBanner({ session }: { session: Session }) {
	const live = useLiveSession(session);
	return configured(live.banners.bottom, "Notice", "bottom");
}
