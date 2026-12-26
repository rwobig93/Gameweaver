import type { ReactNode } from "react";
import classes from "./PageHeader.module.css";

export interface PageHeaderProps {
	/** The page `h1`. */
	title: ReactNode;
	/** Badges or a status beside the title. */
	meta?: ReactNode;
	/** Page actions at the end of the title row, the primary one last; they wrap under the title on narrow screens. */
	actions?: ReactNode;
	/** Shown above the title; pass nothing for a single crumb. */
	breadcrumbs?: ReactNode;
	description?: ReactNode;
	/** Further header content under the title, for example connection details. */
	children?: ReactNode;
	/** A wide picture in the header frame: beside the text from 768px, above it below that. */
	media?: ReactNode;
}

export function PageHeader({ title, meta, actions, breadcrumbs, description, children, media }: PageHeaderProps) {
	const content = (
		<>
			<div className={classes.row}>
				<div className={classes.heading}>
					<h1 className={classes.title}>{title}</h1>
					{meta ? <div className={classes.meta}>{meta}</div> : null}
				</div>
				{actions ? <div className={classes.actions}>{actions}</div> : null}
			</div>
			{description ? <div className={classes.description}>{description}</div> : null}
			{children}
		</>
	);
	return (
		<header className={classes.header}>
			{breadcrumbs ? <div className={classes.breadcrumbs}>{breadcrumbs}</div> : null}
			{media ? (
				<div className={classes.split}>
					<div className={classes.media}>{media}</div>
					<div className={classes.body}>{content}</div>
				</div>
			) : (
				content
			)}
		</header>
	);
}
