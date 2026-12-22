# Site fonts

All three WOFF2 files are local Latin subsets prepared with fontTools. Each family includes its original SIL Open Font License in `licenses/<family>/OFL.txt`. The CMU regular subset maps the source weight class 500 to 400 for the site. Total size is 87,232 bytes.

| File | Source | Retained axes | Bytes |
| --- | --- | --- | --- |
| anybody.woff2 | [Anybody Italic](https://github.com/google/fonts/tree/main/ofl/anybody) | weight 800 to 900, width 50% to 150% | 48,372 |
| archivo.woff2 | [Archivo](https://github.com/google/fonts/tree/main/ofl/archivo) | weight 400 to 600, width fixed at 100% | 19,952 |
| cmu-typewriter-text.woff2 | [CM Unicode](https://ctan.org/pkg/cm-unicode), cmuntt.otf | regular 400 | 18,908 |

Display type uses `Anybody, "Arial Black", Impact, sans-serif`.
Body text uses `"Archivo", "Segoe UI", system-ui, sans-serif`.
Data uses `"CMU Typewriter Text", "Courier New", monospace`.
