import { Link } from "@tanstack/react-router";
import { Badge } from "@/components/ui";
import classes from "./Currency.module.css";
import { useBalance } from "./useCurrency";

/** The balance in the app bar; renders nothing while the currency is off or not loaded. */
export function BalanceBadge() {
	const balance = useBalance();
	if (!balance.data?.enabled) {
		return null;
	}
	const { name, balance: amount } = balance.data;
	return (
		<Link to="/account/currency" className={classes.badge} aria-label={`${name}: ${amount}. Open your ${name} history`}>
			<Badge tone="info">
				{amount} {name}
			</Badge>
		</Link>
	);
}
