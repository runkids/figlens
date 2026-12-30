# Files saved without ZIP

Load this when changing how figlens reads a `.fig` older than Figma's ZIP container.

Today's `.fig` is a ZIP with `canvas.fig`, `meta.json` and `images/`. An older one is the canvas alone: the `fig-kiwi` magic, version 10, and three chunks (schema, message, a PNG thumbnail of the page). `Document::open`, `from_bytes`, `render::images` and `Prepared::from_snapshot` recognize it by its first 8 bytes and use the budgets of [parsing](parsing.md). It has no `meta.json`, so freshness is `unknown`.

## Old names

The embedded schema decodes as usual, but some fields had other names. `src/legacy.rs` renames them once, right after decoding (`Document::decode_message`, `LazyNodes::decode`), so every reader knows only the current names. Add a newly found old name there, never to a reader. It runs only when the schema's `NodeChange` has neither `derivedTextData` nor `styleIdForFill`; a current file is not touched. `node` prints the new names too.

| Old | Read as |
|---|---|
| Layout in `textData` (`glyphs`, `baselines`, `fontMetaData`, `layoutSize`, ...), also in override and derived rows | `derivedTextData` |
| `inheritTextStyleID`, `inheritFillStyleID`, `inheritFillStyleIDForStroke`, `inheritEffectStyleID`, `inheritGridStyleID`: a bare guid | `styleIdForText`, `styleIdForFill`, `styleIdForStrokeFill`, `styleIdForEffect`, `styleIdForGrid`: `{guid}` |
| `image.dataBlob`: the image's bytes are one of the message's blobs | Found by imageRef through `Nodes::image_blobs`, which reads every node on the first image and is kept for the tree. The number is local to one save, so `to_json` leaves it out. |
| A paint with only `imageThumbnail`, a copy of at most 512 px | `image` with `reduced: true`: drawn, reported as `imageResolution` (`approximate`), and `reducedCopy: true` in `inspect --images` |

## Evidence and limits

Measured 2026-12-30 on two public files from 2022, `guidelines.fig` (847 nodes) and `prose-web.fig` (3,210 nodes) of [prose-im/prose-medley](https://github.com/prose-im/prose-medley), against the 400 px page thumbnail inside each file, which can confirm layout and large color areas only. The names above came from comparing their schema with a current one; both files use the same schema, so another old version may hold names not listed here.

- Method: `export <file> 0:1 --max-size 1200`, box-resized to the thumbnail, both over `#e5e5e5`; a pixel counts when the luminance of its difference is over 32.
- Such pixels: 4.97 % and 3.21 % (an empty page: 4.99 % and 10.94 %).
- Most of that is color. A node keeps the paints it had when its style was linked, and 261 of them no longer match the style. #304 reads the paints of linked styles; with it the same files differ by 0.42 % and 2.77 %. The rest seen in the second file is angular gradients, which are drawn as radial ones.
- 127 of 559 image paints hold only the reduced copy; the original is not in the file.
