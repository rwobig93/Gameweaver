import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { json } from "@codemirror/lang-json";
import { xml } from "@codemirror/lang-xml";
import { defaultHighlightStyle, StreamLanguage, syntaxHighlighting } from "@codemirror/language";
import { properties } from "@codemirror/legacy-modes/mode/properties";
import { Compartment, EditorState, type Extension } from "@codemirror/state";
import { drawSelection, EditorView, keymap, lineNumbers } from "@codemirror/view";
import { useEffect, useRef } from "react";
import type { RawFileEditorProps } from "./RawFileEditor";
import classes from "./RawFileEditor.module.css";

function languageOf(language: RawFileEditorProps["language"]): Extension {
	switch (language) {
		case "json":
			return json();
		case "xml":
			return xml();
		case "ini":
			return StreamLanguage.define(properties);
		default:
			return [];
	}
}

/** The CodeMirror 6 view behind `RawFileEditor`; loaded on demand. Tab is not captured, so keyboard users can leave the editor. */
export function RawFileEditorView({ label, value, onChange, language, readOnly = false }: Omit<RawFileEditorProps, "binary">) {
	const host = useRef<HTMLDivElement>(null);
	const view = useRef<EditorView | null>(null);
	const change = useRef(onChange);
	const flags = useRef(new Compartment());
	const initial = useRef({ value, readOnly });
	useEffect(() => {
		change.current = onChange;
	});

	useEffect(() => {
		if (!host.current) {
			return;
		}
		const created = new EditorView({
			parent: host.current,
			state: EditorState.create({
				doc: initial.current.value,
				extensions: [
					lineNumbers(),
					history(),
					drawSelection(),
					syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
					keymap.of([...defaultKeymap, ...historyKeymap]),
					languageOf(language),
					EditorView.contentAttributes.of({ "aria-label": label, "aria-multiline": "true" }),
					flags.current.of([EditorState.readOnly.of(initial.current.readOnly), EditorView.editable.of(!initial.current.readOnly)]),
					EditorView.updateListener.of((update) => {
						if (update.docChanged) {
							change.current(update.state.doc.toString());
						}
					}),
				],
			}),
		});
		view.current = created;
		return () => {
			created.destroy();
			view.current = null;
		};
	}, [label, language]);

	useEffect(() => {
		const current = view.current;
		if (current && current.state.doc.toString() !== value) {
			current.dispatch({ changes: { from: 0, to: current.state.doc.length, insert: value } });
		}
	}, [value]);

	useEffect(() => {
		view.current?.dispatch({ effects: flags.current.reconfigure([EditorState.readOnly.of(readOnly), EditorView.editable.of(!readOnly)]) });
	}, [readOnly]);

	return <div ref={host} className={classes.frame} />;
}
