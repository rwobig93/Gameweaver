import type { ComponentType } from "react";
import { MdVpnKey } from "react-icons/md";
import { SiDiscord, SiGoogle, SiSpotify } from "react-icons/si";
import { cx } from "@/components/ui/cx";
import type { ProviderKind, PublicProvider } from "./api";
import classes from "./ProviderButtons.module.css";

const BRAND_ICONS: Record<ProviderKind, ComponentType> = {
	google: SiGoogle,
	discord: SiDiscord,
	spotify: SiSpotify,
	oidc: MdVpnKey,
};

/** Path that starts a provider sign-in; the server answers with a redirect to the provider. */
export function providerStartPath(slug: string, returnTo: string): string {
	return `/api/v1/auth/oidc/${encodeURIComponent(slug)}/start?return_to=${encodeURIComponent(returnTo)}`;
}

export interface ProviderButtonsProps {
	providers: readonly PublicProvider[];
	/** Already validated with `cleanReturnTo`. */
	returnTo: string;
}

/** One button per enabled provider: brand icon for Google, Discord and Spotify, a key icon for generic OIDC, always with the provider's name. */
export function ProviderButtons({ providers, returnTo }: ProviderButtonsProps) {
	if (providers.length === 0) {
		return null;
	}
	return (
		<ul className={classes.list} aria-label="Sign in with a provider">
			{providers.map((provider) => {
				const Icon = BRAND_ICONS[provider.kind];
				return (
					<li key={provider.slug}>
						{/* A full navigation on purpose: the server sets the binding cookie and redirects away */}
						<a className={cx(classes.button, classes[provider.kind])} href={providerStartPath(provider.slug, returnTo)}>
							<span className={classes.icon} aria-hidden="true">
								<Icon />
							</span>
							Sign in with {provider.display_name}
						</a>
					</li>
				);
			})}
		</ul>
	);
}
