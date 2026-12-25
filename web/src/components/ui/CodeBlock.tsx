import classes from "./CodeBlock.module.css";
import { CopyButton } from "./CopyButton";

export interface CodeBlockProps {
	code: string;
	/** What the text is, for the name of the copy button: "install command" gives "Copy install command". */
	label: string;
	copyable?: boolean;
}

/** Machine text to read or copy: commands, tokens and keys. */
export function CodeBlock({ code, label, copyable = true }: CodeBlockProps) {
	return (
		<div className={classes.block}>
			<pre className={classes.pre}>
				<code>{code}</code>
			</pre>
			{copyable ? <CopyButton text={code} label={`Copy ${label}`} /> : null}
		</div>
	);
}
