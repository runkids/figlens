# Partial semantic fields

`nodes` and bundle `design/nodes.json` add the fields below from the effective expanded node. Existing sizing fields and property assignments are unchanged. These mappings are **not compared with same-version Figma exports**; the response states this once as top-level `_figlens.semantics.verification: "not-compared-with-figma"` (also in `inspect`), not on every node. This is not a claim of REST API parity.

## Layout

| Output | Snapshot source | Supported recorded values |
|---|---|---|
| `constraints.horizontal` | `horizontalConstraint` | MIN → LEFT, MAX → RIGHT, CENTER, SCALE, STRETCH → LEFT_RIGHT |
| `constraints.vertical` | `verticalConstraint` | MIN → TOP, MAX → BOTTOM, CENTER, SCALE, STRETCH → TOP_BOTTOM |
| `layoutGrow` | `stackChildPrimaryGrow` | 0 or 1 on normal-flow children of HORIZONTAL/VERTICAL auto-layout |
| `layoutAlign` | `stackChildAlignSelf` | INHERIT, STRETCH, MIN, CENTER, MAX in the same context |

Missing axes stay absent, so `constraints` can contain only one axis. Swaps retain the original child constraints, grow, align and positioning (including absence) for these new fields; explicit overrides take precedence. Legacy sizing remains unchanged. Unknown enums and growth values are not coerced. Absolute-positioned, grid and non-auto-layout children do not receive grow/align; their recorded but unsupported values are identified in metadata. Existing `layoutSizingHorizontal`/`layoutSizingVertical` HUG/FILL/FIXED rules remain unchanged. A directly selected stored node still uses its actual parent for the new fields.

Each field's metadata contains `source` and `state`: `recorded` means a supported stored value and `unsupported` means a present value/context not emitted. A field whose source is not stored has no entry, and a node with no entries has no `_figlens.semantics`; through 0.11.3 such fields were listed with `state: "absent"`. On 61 screens from four community kits (2026-11-02), those entries plus per-node `verification` were 17–25% of `nodes` output; dropping them, with the wrappers they left empty, made it 18–26% smaller. Recorded does not mean calibrated against Figma. Expanded nodes additionally identify `instanceContext.instanceId` and `sourceNodeId` with `state: "effective"`; this describes the expansion used, not an override history.

## Grid auto layout

| Output | Snapshot source | Emitted |
|---|---|---|
| `gridRowCount`, `gridColumnCount` | entries of `gridRows`, `gridColumns` | on GRID frames |
| `gridRowGap`, `gridColumnGap` | same-named fields | when nonzero |
| `_figlens.gridTracks` `{rows, columns}` | `gridRows`/`gridColumns` ordered by `position`, sized by `gridRowsSizing`/`gridColumnsSizing` | each track as the Plugin API's `GridTrackSize` `{type: FLEX\|FIXED\|HUG, value}` (no value for HUG), `{min, max}` when the two stored sizing functions differ, `null` when a track has no stored size |
| `gridRowSpan`, `gridColumnSpan` | same-named fields | on grid children when not 1 |
| `gridChildHorizontalAlign`, `gridChildVerticalAlign` | same-named fields | on grid children when not `AUTO` |

A swapped grid child keeps its own span and alignment, as other placement does (`expand::GRID_PLACEMENT`, kept out of the search fingerprint). Counts, gaps, spans and alignment are copied from same-named stored fields, so they have no per-field `_figlens.semantics` entry; `gridTracks` is `recorded` when track sizes are stored. REST's `gridRowsSizing`/`gridColumnsSizing` are CSS `grid-template` strings whose exact format Figma does not document, so figlens gives the stored tracks instead of composing one. Children get no `gridRowAnchorIndex`/`gridColumnAnchorIndex`: in 22 grids of one production file (2026-11-02), 17 of 124 stored anchors disagreed with the saved child positions (two grids anchored nearly every child to cell 0,0), all within the 20 grids that also store `gridReflowEnabled`, while child order matched the saved positions row by row in all 22. Children with stored anchors report `gridCell`, and frames with `gridAutoTracks`/`gridReflowEnabled` report `gridAutoPlacement`, in the handoff gaps below. No grid was compared with a Figma export.

## Component definitions

`componentPropertyDefinitions` appears on selected COMPONENT/COMPONENT_SET nodes and on referenced `components`/`componentSets` metadata. Definitions resolve `parentPropDefId` through the same parent lookup used by existing instance property assignments. Provenance entries retain own/resolved definition IDs and source node IDs.

- BOOL/BOOLEAN, TEXT and INSTANCE_SWAP emit their known type. Non-variant names use `name#definitionId`.
- Defaults use the existing selection: `varValue.value`, then the `value` object (or `initialValue` when `value` is not an object). Boolean false and empty text are preserved. A default with the wrong type is omitted and marked unsupported. Swap defaults require a real stored GUID; arbitrary strings and the unset sentinel are omitted.
- Swap `preferredValues.instanceSwapValues` emits only lists entirely composed of COMPONENT/COMPONENT_SET entries with nonempty keys. Unsupported lists are omitted and marked; an explicitly empty supported list remains empty.
- VARIANT emits its name/type only. Default and complete options are not established and are marked unsupported. SLOT and unknown types remain provenance-only. Unresolved parent references do not become guessed definitions.
- Missing definitions are absent, explicitly empty arrays are recorded, and malformed definition lists are unsupported. Metadata distinguishes these from unsupported entries within a recorded list.

`inspect` shows layout fields, type-only definitions and provenance for the nodes it already includes. Definition lists, provenance entries and render diagnostics are each limited to 20 per shown node; counts/truncation remain explicit. Full values stay in `nodes`/bundles. `compare` counts constraints, grow, align and definitions separately, including definitions on referenced component metadata; it does not compare `_figlens` provenance. Asset planning also ignores `_figlens` metadata. Pi mapping signatures and human approval rules are unchanged.

## Dev Mode annotations

| Output | Snapshot source | Emitted |
|---|---|---|
| `annotations[]` | node `annotations` | when nonempty, on any node type |
| `.label`, `.labelMarkdown` | `label`, rich-text HTML (`<p>`, Quill `<ol><li data-list>`, links, emphasis) | `label` as REST plain text, one line per paragraph or list item (with `- `/`1. ` markers); Plugin API `labelMarkdown` keeps emphasis and links. Absent when no text is left (Quill stores an emptied label as `<p><br></p>`). List indentation stops at 8 levels, so output stays linear in a crafted label |
| `.properties[].type` | `properties[].type` (`FILL`, `STACK_SPACING`, …) | REST/Plugin names (`fills`, `itemSpacing`, …); the two enums list the same 33 properties, unknown values pass through |
| `.categoryId` | `categoryId` | Plugin API field, `sessionID:localID`, when set |
| top-level `annotationCategories` `{id: {label, isPreset, color?}}` | the document's `annotationCategories.items` | only the categories emitted annotations name, like `styles`; a preset's label is its enum in title case (`DEVELOPMENT` → `Development`) and has no stored color; a custom one gives its label and lowercase color |
| `devStatus` `{type, description?}` | the page's `handoffStatusMap` entry for the node | `BUILD` → `READY_FOR_DEV`, `COMPLETED`; `NONE` is absent |

An instance sublayer takes its main component sublayer's annotations through the expansion's field merge, like any other field, and an `annotations` override (possibly empty) replaces them. Of 461 empty overrides in two production files, 2 cleared an annotated main sublayer; the rest targeted unannotated ones. In the first file, the one categorized annotation named no stored category and gets no entry; in a held-out file, all three resolved. `labelV2` was empty in every annotation found and is not read. Dev Mode measurements (stored on the start node with only an end-node path, a side flag and two offsets) are reported as a handoff gap below rather than mapped to REST's CANVAS `measurements`.

Evidence (2026-11-03): two production files stored 161 annotations on frames, instances, components, text and rectangles, 17 measurements and one `BUILD` status; six community files stored none. Two held-out production files the change was not written against stored 179 annotated nodes, 12 measurements and 9 `BUILD` statuses: every node's annotation count, properties and label text (tags stripped, references decoded) matched the stored data, all 9 statuses were `READY_FOR_DEV`, and every instance override that set or cleared an annotation showed on the expanded node. No Figma export was compared, and `compare` does not check these fields. `inspect` shows plain labels as previews (see [discovery](discovery.md)); `diff` reports changed annotations, Ready for dev maps and categories in its `properties` facet; below the page or document holding them it counts them as `definition_not_compared` ([diff](diff.md)).

## Known handoff gaps

`nodes` optionally adds `_figlens.handoffDiagnostics` beside `document`. It counts known stored fields the projection does not emit: non-default `leadingTrim`, the text links REST does not tell ([below](#text-links)), ordered-list start/continuation metadata, grid auto-placement settings and stored grid child anchors, layout guides, SLOT relationships and Dev Mode `measurements`. Figma Motion (2026 schema) is reported as `motion`: `KEYFRAME`, `KEYFRAME_TRACK` and `ANIMATION_PRESET_INSTANCE` nodes, and timeline, keyframe, easing, motion-path and animation-preset fields on any node (`easingType` is left out, since prototype transitions store it too). Code layers (`CODE_LAYER`, `CODE_COMPONENT`, `CODE_INSTANCE`, `CODE_FILE`, `CODE_LIBRARY`, `CODE_EMBED`, `NATIVE_CODE_LAYER_INSTANCE` nodes, or `isEmbedCodeLayer`) are reported as `codeLayers`. `CUSTOM_EFFECT_INSTANCE` (shader effects, whose effect types render diagnostics already report) and FigJam's `CODE_BLOCK` are not included. Both come from the embedded schema; none of six sample files (about 47,000 nodes, 2026-11-03) stores either, so they are untested on a real file. Effective nodes retain `_figlens.unrepresented` source-field markers. Cached grid fields outside active grid contexts do not establish grid layout.

Each feature has a node count, reason and up to five example node IDs (at most 1,024 bytes each); `examplesTruncated` discloses omissions. Counts concern the selected expanded subtree, including recorded hidden nodes, independently of inspect depth. Hidden instance descendants are not checked. Exact instance-sublayer selection recomputes the inventory so siblings cannot leak into its counts. Missing diagnostics do not establish complete semantics or Figma parity. Verification remains `not-compared-with-figma`.

`inspect` exposes that inventory as `handoffDiagnostics`; it also preserves existing recorded `textAutoResize`, `textTruncation`, `maxLines` and `textDecoration` in its compact typography, and the [links](#text-links). Full text, style ranges and source markers remain in `nodes`. Bundles retain the inventory in `design/nodes.json`, emit one warning per feature and include those warnings in `context.md`. Asset failures remain separate. Export pixels are unchanged, apart from the colors in the next section; there is no new rendering or inference. Pi's existing discovered tools return the same summary/errors; mapping signatures ignore this metadata. The [raw-field and transport research](handoff-research.md) records evidence and remaining implementation prerequisites.

## Text links

`nodes` emits the stored `hyperlink` of a text in `style.hyperlink` and that of a range in its `styleOverrideTable` entry (#283):

| Stored | Emitted |
|---|---|
| `{url}` | `{type: "URL", url}`, the address unchanged |
| `{guid}` | `{type: "NODE", nodeID}`; inside an instance the id stays the one of the main's layer |
| `{guid}` of a node the file no longer has | `{}` |
| `{}`: no link, or on a range the text's link removed | nothing |

A range whose link was removed and a range that keeps the text's link therefore look the same in REST. `handoffDiagnostics` still reports `hyperlinks` for that case, with the ranges in `styleIds` of the node's `_figlens.unrepresented` record, and for a link that is neither a URL nor a node (`cmsTarget` in the schema, or the unset id; neither seen in a file). `openInNewTab` is not emitted.

`inspect` shows `style.hyperlink` and up to 20 `rangeHyperlinks`, keyed by the range's style id; `characterStyleOverrides` in `nodes` says which characters have it. `null` marks a range the diagnostic names. It leaves out an address over its text preview limit (`urlOmitted: true`; `fullText` raises the limit), because a cut address leads elsewhere. No link is opened. `diff` compares the stored field, not the emitted one.

Evidence (2026-12-31): a file made for this in Figma, against `exportAsync({format: "JSON_REST_V1"})` of the same version. 26 texts the rules were written from and 14 on a page made afterwards had the same links and ranges: URL, `mailto:`, a 1,520 character and a non-ASCII address, node links on the same and another page, deleted targets, removed links, text styles, and overrides in nested instances. An address with a query string was not among them, and the REST API itself was not called.

## Extended variable collections

An extended collection (Figma Enterprise) gives a library's variables its own values. Its modes name the collection and mode they stand for (`parentVariableSetId`, `parentModeId`; figlens also accepts the set's `backingVariableSetId`), and each value is a `VARIABLE_OVERRIDE` record. figlens uses such a value only for a paint that names the record itself, whose id `variables` lists under `missingVariables`. Otherwise:

- Where such a mode is in effect, a paint inside an instance keeps its stored color instead of taking the parent collection's. The stored color is the instance's own when it replaced the paint, else the main component's. A mode of the parent set further in wins again. A library mode further out no longer applies, though the extension may inherit that very value.
- `handoffDiagnostics` counts the layers that bind such a variable (`extendedCollections`) and the colors kept inside instances (`extendedCollectionColors`). Bundles and the preview warn of both; `export` and `compare-image` only of the colors. A frame that names the parent set with a mode of the extension keeps its stored colors without a warning. A layer with a color or effect style takes the style's paints or effects, but keeps its stored color or effect length where it binds the same variable.
- `variables` lists the parent's values and adds `_figlens.extendedCollections`. DTCG export of the extended collection fails with `unknown_collection`.

Evidence (2026-12-30): the field names come from the schema inside a real file, and Figma's Plugin API documents `parentModeId` and extensions of extensions. No available file has such a collection, so this is tested on synthetic files only; how a frame stores the mode it selects is assumed. Read the values only after comparing a real file with Figma.

## Evidence and limits

On 2026-10-26, authorized Aurora and held-out DashArt local snapshots supplied recorded constraint/align values; Aurora additionally supplied growth, inherited text definitions and incomplete variant records. DashArt supplied no component definitions. Positive Boolean and swap/default/preferred-value cases are original synthetic tests, not independent real-file confirmation. Tests cover absence/unknown values, parent resolution, effective instance overrides/swaps, bounded inspection and compare categories.

No paired Figma JSON, PNG or SVG was available. Same-version independent captures are still needed to calibrate the mappings and establish any pixel-fidelity improvement. Snapshot omissions must not be interpreted as Figma defaults. No Dev Mode measurements, full grid semantics, SLOT inference, font reflow or new rendering algorithm is included.

The target shapes are described by the official [REST node types](https://developers.figma.com/docs/rest-api/file-node-types/), [layout constraints](https://developers.figma.com/docs/rest-api/file-property-types/#layoutconstraint) and [component property definitions](https://developers.figma.com/docs/plugins/api/ComponentPropertyDefinitions/). Those documents specify the public target shape; they do not prove the private snapshot mappings.
