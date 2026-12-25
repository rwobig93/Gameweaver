import { MdChevronLeft, MdChevronRight } from "react-icons/md";
import { IconButton } from "@/components/ui";
import classes from "./Pagination.module.css";

export interface PaginationProps {
	page: number;
	perPage: number;
	total: number;
	onPageChange: (page: number) => void;
}

export function pageCount(total: number, perPage: number): number {
	return Math.max(1, Math.ceil(total / perPage));
}

export function Pagination({ page, perPage, total, onPageChange }: PaginationProps) {
	if (total === 0) {
		return null;
	}
	const pages = pageCount(total, perPage);
	const first = (page - 1) * perPage + 1;
	const last = Math.min(total, page * perPage);

	return (
		<nav className={classes.pagination} aria-label="Pagination">
			<span className={classes.range}>
				{first}-{last} of {total}
			</span>
			<IconButton intent="neutral" label="Previous page" disabled={page <= 1} onClick={() => onPageChange(page - 1)}>
				<MdChevronLeft aria-hidden="true" />
			</IconButton>
			<span>
				Page {page} of {pages}
			</span>
			<IconButton intent="neutral" label="Next page" disabled={page >= pages} onClick={() => onPageChange(page + 1)}>
				<MdChevronRight aria-hidden="true" />
			</IconButton>
		</nav>
	);
}
