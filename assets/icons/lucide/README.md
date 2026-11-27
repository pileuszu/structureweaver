# Lucide icon font

StructureWeaver bundles the official [`lucide-static` 1.81.0](https://www.npmjs.com/package/lucide-static/v/1.81.0) icon font from the [Lucide project](https://github.com/lucide-icons/lucide). The npm archive's SHA512 integrity was verified before extraction.

- `lucide.ttf`: unmodified `font/lucide.ttf` from the official package.
- `codepoints.json`: the icon names and codepoints used by the app, extracted from the same package's font metadata.
- `LICENSE`: the package's ISC license and MIT notices for icons derived from Feather.

SHA256 of `lucide.ttf`:

```text
c41d2f61cf58b5e948b09cc1a603892f9e4940f535152e48ab0950d614135dcd
```

Lucide's original icon geometry uses a 24 × 24 grid. Shared panel controls render the font at 18px inside a 28 × 28px hit area, with a 6px hover radius. The same library supplies navigation, document, chat, and panel open/close icons. `src/panel_icons.rs` registers the embedded font, maps icons to their pinned codepoints, and supplies the shared geometry; no runtime icon download is required.

The macOS packaging script copies the complete license notices to `StructureWeaver.app/Contents/Resources/licenses/Lucide-LICENSE.txt`.
