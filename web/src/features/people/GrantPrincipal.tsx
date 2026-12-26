import { Badge } from "@/components/ui";

export interface GrantedTo {
	principal_type: string;
	principal_id: string;
	/** Null when the account or role is gone. */
	principal_name: string | null;
	owner: boolean;
}

function kindOf(grant: GrantedTo): string {
	return grant.principal_type === "role" ? "role" : "user";
}

/** Who a grant is for, as one phrase for button names and confirmations; only a gone grantee is named by its id. */
export function principalLabel(grant: GrantedTo): string {
	return grant.principal_name ? `${kindOf(grant)} ${grant.principal_name}` : `deleted ${kindOf(grant)} ${grant.principal_id}`;
}

/** The "Who" cell of a grant table. */
export function GrantPrincipal({ grant }: { grant: GrantedTo }) {
	return (
		<>
			{grant.principal_name ? (
				<>
					<strong>{grant.principal_name}</strong> <Badge>{grant.principal_type === "role" ? "Role" : "User"}</Badge>
				</>
			) : (
				<>
					Deleted {kindOf(grant)} <code>{grant.principal_id}</code>
				</>
			)}{" "}
			{grant.owner ? <Badge tone="primary">Owner</Badge> : null}
		</>
	);
}
