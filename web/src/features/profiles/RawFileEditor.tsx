import { lazy, Suspense } from "react";
import { Spinner } from "@/components/ui";
import classes from "./RawFileEditor.module.css";

export type EditorLanguage = "json" | "ini" | "xml" | "text";

export interface RawFileEditorProps {
	/** Accessible name of the editing area. */
	label: string;
	value: string;
	onChange: (value: string) => void;
	language: EditorLanguage;
	readOnly?: boolean;
	/** The server flagged the file as binary; it is shown as a notice and never opened for editing. */
	binary?: boolean;
}

// CodeMirror is large, so it loads when an editor is first shown
const Editor = lazy(() => import("./RawFileEditorView").then((module) => ({ default: module.RawFileEditorView })));

/** Code editor with INI, XML and JSON highlighting; refuses files the server marks as binary. */
export function RawFileEditor({ binary = false, ...props }: RawFileEditorProps) {
	if (binary) {
		return (
			<p className={classes.notice} role="note">
				This file is binary and cannot be edited as text.
			</p>
		);
	}
	return (
		<Suspense
			fallback={
				<div className={classes.loading}>
					<Spinner label="Loading editor" />
				</div>
			}
		>
			<Editor {...props} />
		</Suspense>
	);
}
