import { type ConfigRow, DefinitionEdit, type Overlay, type Resolved } from "@/features/profiles/definition";

/** Settings of the server's effective configuration with its unsaved override patches laid over them. */
export function rowsOfEffective(resolved: Resolved, overlay: Overlay): ConfigRow[] {
	return resolved.resources
		.filter((resource) => resource.items.length > 0)
		.flatMap((resource) =>
			resource.items.map(({ item, provenance }) => {
				const patch = DefinitionEdit.patchOf(overlay, resource.key, item);
				const patched = patch !== undefined && !patch.remove && patch.value !== undefined;
				return {
					id: DefinitionEdit.rowId(resource.key, item),
					resourceKey: resource.key,
					resourcePath: DefinitionEdit.pathOf(resource),
					path: item.path ?? "",
					category: item.category ?? "",
					key: item.key ?? "",
					label: DefinitionEdit.label(item),
					value: patched ? (patch.value ?? item.value) : item.value,
					provenance: patched ? ("server_override" as const) : provenance,
					resettable: patched || provenance === "server_override",
				};
			}),
		);
}
