// Looker's file type icons: one charcoal drawing per kind of file, with a tag naming the extension at 48 px and up.
// 48, 64 and 256 px are drawn at 256 units; 16, 20, 24, 32 and 40 px each have their own drawing on whole pixels.
// letters.js has the tag's letters. scripts/New-FileIcons.ps1 renders every extension at every target size through
// render.html and writes the manifest's file type associations.

// Every extension (must equal format::EXTENSIONS; New-FileIcons.ps1 checks), its kind and its Explorer type name.
const KIND_OF = {
  photo: "jpg jpeg jpe jfif png bmp dib tif tiff webp jxr wdp hdp heic heif hif avif jxl jp2 j2k jpf jpx j2c tga icb vda vst dds pcx pnm ppm pgm pbm qoi vtf exr hdr",
  anim: "gif apng heics avifs",
  icon: "ico cur",
  vector: "svg svgz",
  doc: "pdf docx docm dotx dotm pptx pptm ppsx ppsm potx potm xlsx xlsm xltx xltm txt vmt md markdown log ini cfg vdf qc json xml csv tsv yaml yml toml srt vtt nfo ass ssa",
  code: "jsonc html htm css scss less rs mjs cjs jsx tsx c h cpp cc cxx hpp hxx hh cs java kt kts swift go php lua sh bash zsh psd1 sql hlsl glsl js py pyw ps1 psm1 bat cmd rb xaml",
  layers: "psd psb xcf",
  raw: "cr2 cr3 crw nef nrw arw sr2 srf dng orf raf rw2 pef srw 3fr fff rwl iiq mrw dcr kdc erf mef",
  model: "obj stl ply 3mf gltf glb vmf",
  material: "mtl",
  video: "mp4 m4v mov mkv webm avi wmv mxf mts m2ts mpg mpeg 3gp ts flv ogv m2v vob asf f4v 3g2 divx xvid ogm m1v mpv mpe m2p mod tod m2t trp tp dvr-ms rm rmvb dv nsv nuv wtv y4m gxf ivf obu 264 h264 265 hevc bik smk 266 vvc roq vqa str 4xm san snm thp cpk film mve vmd mm tgv tgq mad wve xmv hnm rpl dxa fli flc jv rl2 bfi cdxl paf yop mvi",
  archive: "zip 7z rar tar tgz gz tbz2 tbz bz2 txz xz tzst zst lz4 cab iso cpio lzh lha cbz cbr cb7",
  audio: "mp3 m4a m4b aac flac wav aif aiff ogg oga opus wma mka wv ape caf mp1 mp2 mpa w64 weba ac3 eac3 dts thd mlp mpc tta tak shn amr awb au snd voc gsm xwma dsf dff ra xm it s3m mptm stm 669 mtm med okt far ult umx mo3 dmf amf psm j2b dsm mid midi rmi kar hca adx vag xvag ads ss2 msf brstm bfstm bcstm ast genh xa apm sbc aptx aptxhd qcp dss iamf qoa lc3",
};
const TYPE_NAME = {
  photo: e => ({ EXR: "OpenEXR image", HDR: "Radiance HDR image" })[e] || `${e} image`, anim: e => `${e} animation`, icon: e => e === "CUR" ? "Cursor" : "Icon",
  vector: e => e === "SVGZ" ? "Compressed SVG image" : "SVG image", doc: e => ({ PDF: "PDF document", DOCX: "Word document", DOCM: "Word macro-enabled document", DOTX: "Word template", DOTM: "Word macro-enabled template", PPTX: "PowerPoint presentation", PPTM: "PowerPoint macro-enabled presentation", PPSX: "PowerPoint slide show", PPSM: "PowerPoint macro-enabled slide show", POTX: "PowerPoint template", POTM: "PowerPoint macro-enabled template", XLSX: "Excel workbook", XLSM: "Excel macro-enabled workbook", XLTX: "Excel template", XLTM: "Excel macro-enabled template", TXT: "Text document", VMT: "VMT Source material", MD: "Markdown document", MARKDOWN: "Markdown document", LOG: "Log file", INI: "Configuration settings", CFG: "Configuration file", VDF: "Valve data file", QC: "QC model script", JSON: "JSON file", XML: "XML document", CSV: "CSV spreadsheet", TSV: "TSV spreadsheet", YAML: "YAML file", YML: "YAML file", TOML: "TOML file", SRT: "SRT subtitles", VTT: "WebVTT subtitles", NFO: "NFO info file", ASS: "ASS subtitles", SSA: "SSA subtitles" })[e] || `${e} file`, layers: e => `${e} layered image`, raw: e => `${e} camera RAW`,
  model: e => e === "VMF" ? "VMF Hammer map" : `${e} 3D model`,
  code: e => ({ JSONC: "JSON with comments", HTML: "HTML document", HTM: "HTML document", CSS: "CSS stylesheet", SCSS: "SCSS stylesheet", LESS: "LESS stylesheet", RS: "Rust source file", MJS: "JavaScript module", CJS: "JavaScript file", JS: "JavaScript file", JSX: "JSX source file", TSX: "TSX source file", C: "C source file", H: "C header file", CPP: "C++ source file", CC: "C++ source file", CXX: "C++ source file", HPP: "C++ header file", HXX: "C++ header file", HH: "C++ header file", CS: "C# source file", JAVA: "Java source file", KT: "Kotlin source file", KTS: "Kotlin script", SWIFT: "Swift source file", GO: "Go source file", PHP: "PHP script", LUA: "Lua script", SH: "Shell script", BASH: "Bash script", ZSH: "Zsh script", PSD1: "PowerShell data file", PS1: "PowerShell script", PSM1: "PowerShell module", SQL: "SQL script", HLSL: "HLSL shader", GLSL: "GLSL shader", PY: "Python script", PYW: "Python script", BAT: "Batch file", CMD: "Command script", RB: "Ruby script", XAML: "XAML document" })[e] || `${e} source file`,
  material: () => "MTL material library", video: e => ({ TS: "MPEG-TS video", VOB: "DVD video", M2V: "MPEG-2 video", M2T: "MPEG-TS video", TRP: "MPEG-TS video", TP: "MPEG-TS video", M1V: "MPEG-1 video", MPV: "MPEG video", MPE: "MPEG video", M2P: "MPEG-PS video", RM: "RealMedia video", RMVB: "RealMedia video", "DVR-MS": "DVR-MS recording", WTV: "Windows recorded TV", Y4M: "YUV4MPEG video", "264": "H.264 video stream", H264: "H.264 video stream", "265": "HEVC video stream", HEVC: "HEVC video stream", OBU: "AV1 video stream", IVF: "IVF video", BIK: "Bink video", SMK: "Smacker video" })[e] || `${e} video`,
  archive: e => ({ ZIP: "ZIP archive", "7Z": "7-Zip archive", RAR: "RAR archive", TAR: "TAR archive", ISO: "Disc image", CAB: "Cabinet file", CBZ: "Comic book archive", CBR: "Comic book archive", CB7: "Comic book archive", GZ: "Gzip archive", TGZ: "Gzip archive", BZ2: "Bzip2 archive", XZ: "XZ archive", ZST: "Zstandard archive" })[e] || `${e} archive`,
  audio: e => ({ RA: "RealAudio", THD: "Dolby TrueHD audio", MLP: "MLP audio", DSF: "DSD audio", DFF: "DSD audio", SHN: "Shorten audio", MPC: "Musepack audio", AU: "AU audio", SND: "AU audio", VOC: "Creative Voice audio", MID: "MIDI music", MIDI: "MIDI music", RMI: "MIDI music", KAR: "Karaoke MIDI music", XM: "XM module", IT: "Impulse Tracker module", S3M: "S3M module", MPTM: "OpenMPT module", STM: "STM module", "669": "669 module", MTM: "MTM module", MED: "MED module", OKT: "Oktalyzer module", FAR: "Farandole module", ULT: "UltraTracker module", UMX: "Unreal music", MO3: "MO3 module", DMF: "DMF module", AMF: "AMF module", PSM: "PSM module", J2B: "Jazz2 music", DSM: "DSM module" })[e] || `${e} audio`,
};

// ---- Colours ----
// Charcoal with a white symbol and tag, and a lighter hairline round every part, so one set shows on dark and light
// alike (Explorer and the desktop have one picture for both).
const PAGE = "#2E3038", INK = "#F6F7FA", LINE = "#777B88", FOLD = "#5A5E6A";
const BACK = "#1B1C21"; // the card behind an animation
const LAYER = ["#24262C", "#4B4E59", INK]; // bottom to top
const CUBE = ["#B9BCC6", "#5A5E6A", PAGE]; // top, left, right
const BALL = `<stop offset="0" stop-color="#FFFFFF"/><stop offset=".38" stop-color="#7C808D"/><stop offset="1" stop-color="#24262C"/>`;
const TAG = [INK, "#141414", BACK]; // box, letters, edge

// ---- Shapes ----
// Corners are continuous, as the app's are (native/src/squircle.rs, the same curve): each eases out of its two edges over
// 1.53 x its radius, and goes back towards round where they're too short for that, so bars keep round ends.
const APPLE = [[1.5286648, 0], [1.088493, 0], [.8684069, 0], [.6699343, .065496], [.3728283, .187617], [.187617, .3728283], [.065496, .6699343], [0, .8684069], [0, 1.088493], [0, 1.5286648]];
const ROUND = [[1, 0], [.88657, 0], [.77397, .01931], [.66701, .05708], [.38195, .15774], [.15774, .38195], [.05708, .66701], [.01931, .77397], [0, .88657], [0, 1]];
const num = v => +v.toFixed(3);
// A path through `points`, each [x, y, corner radius]; `open` for a line rather than a shape.
function line(points, open = false) {
  const n = points.length, to = (a, b) => { const l = Math.hypot(b[0] - a[0], b[1] - a[1]); return [(b[0] - a[0]) / l, (b[1] - a[1]) / l, l]; };
  return points.map((p, i) => {
    if (!p[2] || open && (i === 0 || i === n - 1)) return `${i ? "L" : "M"}${num(p[0])} ${num(p[1])}`;
    const [ax, ay, al] = to(p, points[(i + n - 1) % n]), [bx, by, bl] = to(p, points[(i + 1) % n]);
    // How far from the corner a circle of that radius leaves the edges (the radius itself at a right angle).
    const room = Math.min(al, bl) / 2, t = Math.min(room, p[2] / Math.tan(Math.acos(Math.max(-1, Math.min(1, ax * bx + ay * by))) / 2));
    const k = Math.max(0, Math.min(1, (room / t - 1) / (APPLE[0][0] - 1)));
    const c = APPLE.map((q, j) => { const [u, v] = [0, 1].map(m => (ROUND[j][m] + (q[m] - ROUND[j][m]) * k) * t); return `${num(p[0] + ax * u + bx * v)} ${num(p[1] + ay * u + by * v)}`; });
    return `${i ? "L" : "M"}${c[0]} C${c.slice(1).join(" ")}`;
  }).join(" ") + (open ? "" : " Z");
}
function box(...v) {
  const [x, y, w, h, r = 0] = v.map(Number);
  return line([[x, y, r], [x + w, y, r], [x + w, y + h, r], [x, y + h, r]]);
}
// A polygon `d` (straight lines only) grown by `by`, its outward corners rounded by as much.
function grown(d, by) {
  const pts = []; let x = 0, y = 0;
  for (const [, c, a] of d.matchAll(/([MLHVZ])([^MLHVZ]*)/g)) {
    const v = a.trim().split(/[\s,]+/).map(Number);
    if (c === "Z") continue;
    if (c === "H") x = v[0]; else if (c === "V") y = v[0]; else [x, y] = v;
    pts.push([x, y]);
  }
  const n = pts.length, side = Math.sign(pts.reduce((s, p, i) => { const q = pts[(i + 1) % n]; return s + p[0] * q[1] - q[0] * p[1]; }, 0));
  return line(pts.map((p, i) => {
    const a = pts[(i + n - 1) % n], b = pts[(i + 1) % n], la = Math.hypot(p[0] - a[0], p[1] - a[1]), lb = Math.hypot(b[0] - p[0], b[1] - p[1]);
    const u = [(p[0] - a[0]) / la, (p[1] - a[1]) / la], v = [(b[0] - p[0]) / lb, (b[1] - p[1]) / lb], turn = (u[0] * v[1] - u[1] * v[0]) * side;
    const m = by * side / (1 + u[0] * v[0] + u[1] * v[1]);
    return [p[0] + (u[1] + v[1]) * m, p[1] - (u[0] + v[0]) * m, turn > 0 ? by : 0];
  }));
}
const rect = (x, y, w, h, fill = INK, r = 0) => r ? `<path d="${box(x, y, w, h, r)}" fill="${fill}"/>` : `<rect x="${x}" y="${y}" width="${w}" height="${h}" fill="${fill}"/>`;
const circle = (x, y, r, fill = INK) => `<circle cx="${x}" cy="${y}" r="${r}" fill="${fill}"/>`;
// `w`: twice how much bigger it is than `d`, its corners rounded by that.
const path = (d, fill = INK, w = 0) => `<path d="${w ? grown(d, w / 2) : d}" fill="${fill}"/>`;
const stroke = (d, w, color = INK) => `<path d="${d}" fill="none" stroke="${color}" stroke-width="${w}" stroke-linejoin="round" stroke-linecap="round"/>`;
const twice = body => `<g transform="scale(2)">${body}</g>`;
// A part of an icon: its silhouette's path and colour, and `twice` its size. `twiceOf` doubles a whole part.
const shape = (d, fill = PAGE) => ({ d, fill, k: 1 });
const card = (x, y, w, h, fill = PAGE, r = 0) => shape(box(x, y, w, h, r), fill);
const disc = (x, y, r, fill) => shape(`M${x - r} ${y} A${r} ${r} 0 1 1 ${x + r} ${y} A${r} ${r} 0 1 1 ${x - r} ${y} Z`, fill);
const twiceOf = part => part.map(p => typeof p === "string" ? twice(p) : { ...p, k: 2 });
// Marks drawn pixel by pixel, where a curve or a slant would only blur.
const bits = (x, y, rows) => rows.map((r, j) => [...r].map((c, i) => c === "#" ? rect(x + i, y + j, 1, 1) : "").join("")).join("");
const mirrored = rows => rows.map(r => r + "  " + [...r].reverse().join(""));
// The value for 16, 20, 24 or 32 px.
const by = (n, a, b, c, d) => ({ 16: a, 20: b, 24: c, 32: d })[n];

// The parts from back to front, each with a hairline just inside its own edge, 1 px wide (`w`, in the drawing's units).
// A part is its shapes, then what's drawn on them. The line is as wide round a corner as along an edge: the part drawn in
// the line's colour, then itself again less `w` all round (a filter that shrank it by a square made corners 1.4 x as wide).
// `seam` is a line where two parts meet edge to edge; `top` is drawn over it all, without a hairline.
let masks = 0;
function outlined(w, parts, seam = "", top = "") {
  const draw = (p, more) => `<path d="${p.d}"${p.k > 1 ? ` transform="scale(${p.k})"` : ""} ${more}/>`;
  const mask = (id, body) => `<mask id="${id}" maskUnits="userSpaceOnUse" x="0" y="0" width="256" height="256">${body}</mask>`;
  return parts.map(part => {
    const shapes = part.filter(p => typeof p !== "string"), marks = part.filter(p => typeof p === "string").join(""), id = `m${masks++}`;
    const less = p => draw(p, `fill="#FFF" stroke="#000" stroke-width="${2 * w / p.k}"`);
    const inside = shapes.length === 1 ? less(shapes[0]) : shapes.map((p, i) => mask(`${id}-${i}`, less(p)) + `<g mask="url(#${id}-${i})">${draw(p, 'fill="#FFF"')}</g>`).join("");
    return mask(id, inside) + shapes.map(p => draw(p, `fill="${LINE}"`)).join("") + `<g mask="url(#${id})">${shapes.map(p => draw(p, `fill="${p.fill}"`)).join("")}${marks}</g>`;
  }).join("")
    + (seam ? `<path d="${seam}" fill="none" stroke="${LINE}" stroke-width="${w}" stroke-linejoin="round"/>` : "") + top;
}
const hair = n => Math.max(4, 256 / n); // the hairline at 48 px and up

// A pie with a quarter pulled out by `g`.
const pie = (x, y, r, g) => path(`M${x} ${y} V${y - r} A${r} ${r} 0 1 0 ${x + r} ${y} Z`) + path(`M${x + g} ${y - g} V${y - g - r + g * .4} A${r - g * .4} ${r - g * .4} 0 0 1 ${x + r - g * .4 + g} ${y - g} Z`);

// ---- 48 px and up: 256 units ----
// The nearest whole pixel at 48 and 64, the same either side of the middle: an edge between two pixels spreads its
// hairline over both, fainter than the line round the corners. The 256 one is mostly seen scaled to 96 or 128, where
// every 8 units is whole pixels.
const whole = n => v => { const u = n === 256 ? 8 : 256 / n; return 128 + Math.sign(v - 128) * Math.round(Math.abs(v - 128) / u) * u; };
function cardL(n, x, y, w, h, fill, r) { const p = whole(n), a = p(x), b = p(y); return card(a, b, p(x + w) - a, p(y + h) - b, fill, r); }
function pageL(n, mark) {
  const [l, t, fx, r, b] = [50, 10, 166, 218, 246].map(whole(n)), fy = t + r - fx, q = n < 256 ? 128 / n : 0; // q: the seam onto whole pixels too
  return outlined(hair(n), [[shape(line([[l, t, 14], [fx, t], [r, fy], [r, b, 14], [l, b, 14]])), path(line([[fx, t], [fx, fy, 12], [r, fy]]), FOLD)]],
    line([[fx + q, t], [fx + q, fy - q, 12], [r, fy - q]], true), mark);
}
// Rectangles whose edges land on whole pixels at 48 and 64.
function snapped(n) {
  const u = 256 / n, r = v => Math.round(v / u) * u;
  return (x, y, w, h, q) => rect(r(x), r(y), r(x + w) - r(x), r(y + h) - r(y), INK, n === 256 ? q : Math.min(q, u));
}
function sceneL(x, y, w, h) {
  const X = f => (x + f * w).toFixed(1), Y = f => (y + f * h).toFixed(1);
  return circle(X(.72), Y(.28), (Math.min(w, h) * .11).toFixed(1)) + path(`M${X(.1)} ${Y(.86)} L${X(.4)} ${Y(.44)} L${X(.6)} ${Y(.68)} L${X(.72)} ${Y(.54)} L${X(.9)} ${Y(.86)} Z`, INK, 8);
}
// A folder with a zipper across it, for archives. The folder's parts and the strip under the teeth have a hairline; the
// light parts (the slider, and the pull hanging from it) a dark edge round them, as the tag has. A corner inside another
// is that one's less the distance between them, and an edge round a part is the part's plus its width.
const lit = (e, x, y, w, h, r) => rect(x - e, y - e, w + 2 * e, h + 2 * e, BACK, r + e) + rect(x, y, w, h, INK, r);
// The back and the front: left, right, top, bottom; the tab's width and the step down from it; the front's top and the step
// up along it; the corners, and the steps' corners. The back's foot is behind the front, so only one draws the bottom corners.
const folder = (x0, x1, t, b, tab, down, f, up, r, c) => {
  const m = x0 + tab + down / 2;
  return [[shape(line([[x0, t, r], [x0 + tab, t, c], [x0 + tab + down, t + down, c], [x1, t + down, r], [x1, (f + b) / 2], [x0, (f + b) / 2]]), FOLD)],
    shape(line([[x0, f, r], ...(up ? [[m - up / 2, f, c], [m + up / 2, f - up, c]] : []), [x1, f - up, r], [x1, b, r], [x0, b, r]]))];
};
function archiveL(n) {
  const u = 256 / n, big = n === 256, w = whole(n), q = v => big ? v : Math.round(v / u) * u, e = big ? 5 : u, r = 12;
  const x0 = w(8), x1 = w(248), sy = q(120), sh = q(152) - sy, sx = q(20), sw = q(40), i = q(7), py = q(140), pw = sw - 2 * i, pb = q(204), k = q(8), hy = q(176);
  const pull = lit(e, sx, q(116), sw, q(156) - q(116), r) + lit(e, sx + i, py, pw, pb - py, r) + rect(sx + i + k, hy, pw - 2 * k, pb - k - hy, BACK, r - k);
  // The teeth, from the slider to the folder's edge, where the last is a tooth's gap from its outline. At 256 they're spaced
  // to fit; at 48 and 64, where they stay on whole pixels, the first can start under the slider.
  const tw = n === 48 ? u : 8, th = q(big ? 13 : 12), d = big ? 7 : u, a = sx + sw + e, gap = 4 * (n === 48 ? 4 / 3 : 1), last = x1 - hair(n) - gap - tw;
  const count = big ? Math.round((last - a - gap) / 12) : Math.floor((last - a + tw - u) / (tw + gap)), step = big ? (last - a - gap) / count : tw + gap;
  let teeth = ""; for (let j = 0; j <= count; j++) teeth += rect(last - j * step, j % 2 ? sy + sh - d - th : sy + d, tw, th, INK, big ? 3 : 0);
  const [back, front] = folder(x0, x1, w(32), w(224), q(80), q(24), w(88), q(16), 20, r);
  return outlined(hair(n), [back, [front], [card(x0, sy, x1 - x0, sh, BACK), teeth]], "", pull);
}
// 16 to 40 px: the folder; the strip's top and height; the teeth's width, step and height, and the two rows they're in; the
// slider and the pull; the hole in it. 16 and 20 px have no room for lines along the strip or edges round the pull.
const ZIPPED = {
  16: [[0, 16, 1, 15, 5, 2, 5, 0, 1.5, 1], [7, 4], [1, 1, 1, 8, 9], [2, 7, 4, 3], [3, 10, 2, 3]],
  20: [[0, 20, 2, 18, 6, 2, 6, 0, 2, 1], [8, 5], [1, 2, 2, 9, 10], [2, 8, 5, 4], [3, 12, 3, 4]],
  24: [[1, 23, 3, 21, 7, 2, 8, 1, 2, 1], [10, 5], [1, 2, 2, 11, 12], [3, 9, 5, 6, 1.2], [4, 13, 3, 6, 1.2], [5, 16, 1, 1]],
  32: [[1, 31, 4, 28, 9, 3, 11, 2, 2.5, 1.5], [14, 6], [1, 2, 2, 15, 17], [3, 13, 6, 8, 1.5], [4, 18, 4, 8, 1.5], [5, 22, 2, 2]],
  40: [[1, 39, 5, 35, 12, 4, 14, 3, 3, 2], [18, 7], [2, 3, 3, 19, 21], [4, 17, 8, 9, 2], [5, 23, 6, 10, 2], [7, 28, 2, 3]],
};
function archiveS(n) {
  const [at, [sy, sh], [tw, step, th, ...rows], slider, pull, hole] = ZIPPED[n], [back, front] = folder(...at), [x0, x1] = at, [sx, , sw] = slider;
  let teeth = ""; for (let x = x1 - 2 - tw, j = 0; x >= sx + sw + 1; x -= step, j++) teeth += rect(x, rows[j % 2], tw, th);
  if (hole) return outlined(1, [back, [front], [card(x0, sy, x1 - x0, sh, BACK), teeth]], "", lit(1, ...slider) + lit(1, ...pull) + rect(...hole, BACK));
  return outlined(1, [back, [front, rect(x0, sy, x1 - x0, sh, BACK) + teeth]], "", rect(...slider) + rect(sx, pull[1], sw, 1, BACK) + rect(...pull));
}
const LARGE = {
  doc: n => pageL(n, [[82, 108], [116, 108], [150, 72]].map(([y, w]) => rect(80, y, w, 16, INK, 8)).join("")),
  code: n => pageL(n, stroke("M104 98 L78 128 L104 158 M164 98 L190 128 L164 158", 15) + stroke("M144 88 L124 168", 12)),
  pdf: n => { const s = snapped(n); return pageL(n, s(80, 82, 48, 48, 7) + s(144, 82, 44, 16, 8) + s(144, 114, 44, 16, 8) + s(80, 146, 108, 16, 8)); },
  // The W in the middle of the space between the folded corner and the tag, its top and bottom on whole pixels.
  word: n => {
    const [d, [x0, y0, x1, y1]] = WORD_W, u = 256 / n, t = Math.round(79 / u) * u, b = Math.round(161 / u) * u, k = (b - t) / (y1 - y0);
    return pageL(n, `<path fill="${INK}" transform="translate(${134 - (x0 + x1) / 2 * k} ${b + y0 * k}) scale(${k})" d="${d}"/>`);
  },
  sheet: n => { const s = snapped(n); return pageL(n, [82, 114, 146].map(y => [80, 120, 160].map(x => s(x, y, 28, 20, 4)).join("")).join("")); },
  slides: n => pageL(n, pie(130, 122, 42, 11)),
  photo: n => outlined(hair(n), [[cardL(n, 12, 32, 232, 192, PAGE, 26), sceneL(12, 32, 232, 192)]]),
  anim: n => {
    const [a, b] = n === 256 ? [8, 24] : [12, 20]; // the front one's left, and the step to the next (the same each time)
    return outlined(hair(n), [[cardL(n, a + 2 * b, 16 - (b - 20) * 2, 192, 160, BACK, 24)], [cardL(n, a + b, 36 - (b - 20), 192, 160, PAGE, 24)], [cardL(n, a, 60 - (b - 20), 192, 176 + (b - 20) * 2, PAGE, 24)]], "", sceneL(a, 60, 192, 176));
  },
  raw: n => outlined(hair(n), [[shape(line([[100.9, whole(n)(26), 16], [155.1, whole(n)(26), 16], [189.2, 90], [66.8, 90]])), cardL(n, 10, 66, 236, 164, PAGE, 30), circle(128, 150, 58) + circle(128, 150, 38, PAGE) + circle(114, 136, 10) + rect(196, 88, 30, 16, INK, 6)]]),
  video: n => outlined(hair(n), [[cardL(n, 8, 36, 240, 184, PAGE, 26), [62, 100, 138, 176].map(y => rect(22, y, 18, 18, INK, 5) + rect(216, y, 18, 18, INK, 5)).join("") + path("M101 94 L165 128 L101 162 Z", INK, 14)]]),
  audio: n => outlined(hair(n), [[cardL(n, 12, 12, 232, 232, PAGE, 30), [.4, .75, 1, .75, .4].map((h, i) => rect(45 + i * 36, (128 - h * 78).toFixed(1), 22, (h * 156).toFixed(1), INK, 11)).join("")]]),
  icon: n => {
    let s = ""; const c = 176 / 6;
    for (let y = 0; y < 6; y++) for (let x = 0; x < 6; x++) if ((x + y) % 2 === 0) s += rect(40 + x * c, 40 + y * c, c, c);
    return outlined(hair(n), [[cardL(n, 12, 12, 232, 232, PAGE, 26), s]]);
  },
  // An S that is the same turned upside down, between two squares; both sit on whole pixels at 48 and 64.
  vector: n => {
    const u = 256 / n, mid = v => (Math.floor(v / u) + .5) * u, a = (2 * Math.round((36 / u - 1) / 2) + 1) * u, x0 = mid(62), x1 = mid(196), y0 = mid(180), y1 = mid(68), h = 92;
    return outlined(hair(n), [[cardL(n, 14, 14, 228, 228, PAGE, 30)]], "", stroke(`M${x0} ${y0} C${x0} ${y0 - h} ${x1} ${y1 + h} ${x1} ${y1}`, 17) + rect(x0 - a / 2, y0 - a / 2, a, a, INK, 5) + rect(x1 - a / 2, y1 - a / 2, a, a, INK, 5));
  },
  layers: n => outlined(hair(n), [172, 128, 84].map((y, i) => [shape(grown(`M128 ${y - 60} L240 ${y} L128 ${y + 60} L16 ${y} Z`, 5), LAYER[i])])),
  // A true isometric cube: nine edges of one length, all one line width (`outlined` came out thicker on the slanted ones).
  model: n => {
    const L = 114, X = L * Math.sqrt(3) / 2, p = (x, y) => `${(128 + x * X).toFixed(2)} ${(128 + y * L).toFixed(2)}`;
    const T = p(0, -1), R1 = p(1, -.5), R2 = p(1, .5), B = p(0, 1), L2 = p(-1, .5), L1 = p(-1, -.5), M = p(0, 0);
    return path(`M${T} L${R1} L${M} L${L1} Z`, CUBE[0]) + path(`M${L1} L${M} L${B} L${L2} Z`, CUBE[1]) + path(`M${R1} L${M} L${B} L${R2} Z`, CUBE[2])
      + stroke(`M${T} L${R1} L${R2} L${B} L${L2} L${L1} Z M${L1} L${M} L${R1} M${M} L${B}`, Math.max(5, 256 / n), LINE);
  },
  material: n => `<ellipse cx="128" cy="230" rx="84" ry="12" fill="#000" opacity=".35"/>` + outlined(hair(n), [[`<radialGradient id="ball" cx="38%" cy="32%" r="72%">${BALL}</radialGradient>`, disc(128, 120, 104, "url(#ball)")]]),
  archive: archiveL,
};

// ---- 16, 20, 24 and 32 px: each on its own pixel grid, so edges land on whole pixels ----
// The page: [left, top, right, bottom, folded corner, corner radius].
const SHEETS = { 16: [2, 0, 14, 16, 4, 1.5], 20: [3, 0, 17, 20, 5, 2], 24: [3, 1, 21, 23, 6, 2], 32: [4, 1, 28, 31, 8, 3] };
function sheetS(n) {
  const [x0, y0, x1, y1, f, r] = SHEETS[n];
  return [shape(line([[x0, y0, r], [x1 - f, y0], [x1, y0 + f], [x1, y1, r], [x0, y1, r]])), path(line([[x1 - f, y0], [x1 - f, y0 + f, 1], [x1, y0 + f]]), FOLD)];
}
function pageS(n, mark) { const [, y0, x1, , f] = SHEETS[n]; return outlined(1, [sheetS(n)], `M${x1 - f + .5} ${y0} V${y0 + f - .5} H${x1}`, mark); }
const tile = n => by(n, card(0, 0, 16, 16, PAGE, 2.5), card(0, 0, 20, 20, PAGE, 3), card(1, 1, 22, 22, PAGE, 3.5), card(1, 1, 30, 30, PAGE, 4.5));
const wide = n => by(n, card(0, 2, 16, 12, PAGE, 2), card(0, 2, 20, 16, PAGE, 3), card(1, 3, 22, 18, PAGE, 3), card(1, 4, 30, 24, PAGE, 4));
// A flat diamond of whole pixels, 2 across for 1 down, `h` rows to its middle: its edge, then its inside.
function diamond(c, y, h, fill) {
  let s = "";
  for (let i = 0; i < 2 * h; i++) { const j = i < h ? i : 2 * h - 1 - i, w = 2 * j + 1; s += rect(c - w, y + i, 2 * w, 1, LINE) + (j ? rect(c - w + 2, y + i, 2 * w - 4, 1, fill) : ""); }
  return s;
}
const layersS = (c, y, gap, h) => LAYER.map((f, i) => diamond(c, y + (2 - i) * gap, h, f)).join("");
// An odd number of pixels across, so the middle edge is one pixel wide like all the others.
function cubeS(n, h) {
  const m = 2 * h - 1, d = 2 * h, o = Math.floor((n - (4 * h - 1)) / 2); let s = "";
  for (let x = -m; x <= m; x++) {
    const i = Math.floor(Math.abs(x) / 2), hi = o + i, lo = o + 2 * h - 2 - i; // the top face's far and near edge in this column
    const col = (y, k, f) => k > 0 ? rect(o + m + x, y, 1, k, f) : "", line = x === 0 || Math.abs(x) === m;
    s += col(hi, 1, LINE) + col(hi + 1, lo - hi - 1, CUBE[0]) + col(lo, 1, LINE) + col(lo + 1, d - 1, line ? LINE : x < 0 ? CUBE[1] : CUBE[2]) + col(lo + d, 1, LINE);
  }
  return s;
}
// The kinds that are one shape: 40 px uses their 20 px drawing at twice its size.
const SOLID = {
  photo: n => [wide(n), path(by(n, "M2 12 L6 6 L9 10 L11 8 L14 12 Z", "M3 15 L8 7 L12 12 L14 10 L17 15 Z", "M4 18 L10 8 L14 14 L16 11 L20 18 Z", "M5 24 L13 11 L18 19 L21 15 L27 24 Z"))],
  raw: n => {
    const [x, y, w, h, hx, hy, hw, cy, r, i] = by(n, [0, 4, 16, 10, 5, 2, 6, 9, 4, 2], [0, 5, 20, 12, 6, 2, 8, 11, 5, 3], [1, 6, 22, 14, 8, 3, 8, 13, 5, 3], [1, 8, 30, 20, 10, 4, 12, 18, 8, 5]);
    // (The top's foot is well inside the body, or the body's line would cross it.)
    const foot = y + 4, out = 2 * (foot - hy - .5) / (y + .5 - hy);
    return [shape(grown(`M${hx + .5 - out} ${foot} L${hx + .5} ${hy + .5} H${hx + hw - .5} L${hx + hw - .5 + out} ${foot} Z`, .5)), card(x, y, w, h, PAGE, n / 8), circle(n / 2, cy, r) + circle(n / 2, cy, i, PAGE)];
  },
  video: n => {
    const [ys, h, x, play] = by(n, [[3, 7, 11], 2, 1, "M6 5 L11 8 L6 11 Z"], [[4, 9, 14], 2, 2, "M8 6 L14 10 L8 14 Z"], [[5, 11, 17], 2, 3, "M9 7 L17 12 L9 17 Z"], [[7, 14, 22], 3, 3, "M12 10 L22 16 L12 22 Z"]);
    return [wide(n), ys.map(y => rect(x, y, h, h) + rect(n - x - h, y, h, h)).join("") + path(play)];
  },
  audio: n => {
    const [x, w, p, hs, mid] = by(n, [1, 2, 3, [2, 4, 6, 4, 2], 8], [3, 2, 3, [2, 5, 7, 5, 2], 10], [3, 2, 4, [3, 6, 8, 6, 3], 12], [4, 3, 5, [4, 8, 11, 8, 4], 15.5]);
    return [n === 32 ? card(0, 0, 31, 31, PAGE, 4.5) : tile(n), hs.map((h, i) => rect(x + i * p, mid - h, w, h * 2, INK, w / 4)).join("")];
  },
  icon: n => {
    const c = by(n, 3, 4, 5, 6), o = (n - 4 * c) / 2; let s = "";
    for (let y = 0; y < 4; y++) for (let x = 0; x < 4; x++) if ((x + y) % 2 === 0) s += rect(o + x * c, o + y * c, c, c);
    return [card(0, 0, n, n, PAGE, n / 8), s];
  },
  material: n => [`<radialGradient id="ball" cx="36%" cy="32%" r="75%">${BALL}</radialGradient>`, disc(n / 2, n / 2, n / 2 - .5, "url(#ball)")],
};
const PIE8 = ["...#.##.", ".###.###", "####.###", "####....", "########", "########", ".######.", "..####.."];
const PIE9 = ["...##.##.", ".####.###", "#####.###", "#####....", "#########", "#########", ".#######.", "..#####.."];
const pdfS = n => by(n, rect(4, 6, 4, 4) + rect(9, 6, 3, 1) + rect(9, 9, 3, 1) + rect(4, 12, 8, 1), rect(5, 7, 5, 5) + rect(11, 7, 4, 2) + rect(11, 10, 4, 2) + rect(5, 14, 10, 2),
  rect(6, 9, 5, 5) + rect(13, 9, 5, 2) + rect(13, 12, 5, 2) + rect(6, 16, 12, 2), rect(8, 12, 7, 7, INK, 1) + rect(17, 12, 7, 3, INK, 1) + rect(17, 16, 7, 3, INK, 1) + rect(8, 22, 16, 3, INK, 1));
const grid = (xs, ys, w, h, r = 0) => ys.map(y => xs.map(x => rect(x, y, w, h, INK, r)).join("")).join("");
const SMALL = {
  doc: n => pageS(n, by(n, rect(4, 6, 8, 1) + rect(4, 9, 8, 1) + rect(4, 12, 5, 1), rect(5, 8, 10, 2) + rect(5, 12, 10, 2) + rect(5, 16, 6, 2), rect(6, 9, 12, 2) + rect(6, 13, 12, 2) + rect(6, 17, 7, 2), rect(8, 12, 16, 3, INK, 1) + rect(8, 18, 16, 3, INK, 1) + rect(8, 24, 10, 3, INK, 1))),
  code: n => pageS(n, n === 32 ? stroke("M13 11 L9 16 L13 21 M19 11 L23 16 L19 21", 2.8) + stroke("M17.4 10 L14.6 22", 2.4) : bits(...by(n,
    [3, 6, mirrored(["..##", ".##.", "##..", ".##.", "..##"])],
    [4, 7, mirrored(["...##", "..##.", ".##..", "##...", ".##..", "..##.", "...##"])],
    [5, 8, mirrored(["....##", "...##.", "..##..", ".##...", "##....", ".##...", "..##..", "...##.", "....##"])]))),
  pdf: n => pageS(n, pdfS(n)),
  word: n => pageS(n, n === 32 ? stroke("M8.5 14 L12.2 25 L16 17.3 L19.8 25 L23.5 14", 3) : bits(...by(n,
    [3, 7, ["##..##..##", "##..##..##", "##..##..##", "##.####.##", ".###..###.", ".##....##."]],
    [4, 9, ["##...##...##", "##...##...##", ".##.####.##.", ".##.####.##.", ".####..####.", "..##....##..", "..##....##.."]],
    [5, 11, ["##....##....##", "##....##....##", ".##..####..##.", ".##..####..##.", ".##.##..##.##.", "..####..####..", "..###....###..", "...##....##..."]]))),
  sheet: n => pageS(n, by(n, grid([4, 9], [6, 9, 12], 3, 2), grid([5, 11], [8, 12, 16], 4, 2), grid([5, 10, 15], [9, 13, 17], 4, 3), grid([8, 14, 20], [12, 18, 24], 4, 4, .5))),
  slides: n => pageS(n, by(n, bits(4, 6, PIE8), bits(5, 8, PIE9), pie(11, 16, 5, 1), pie(15, 21, 7, 2))),
  anim: n => outlined(1, by(n, [[card(4, 1, 12, 10, BACK, 2)], [card(0, 4, 13, 11, PAGE, 2)]], [[card(5, 1, 15, 13, BACK, 2.5)], [card(0, 5, 16, 14, PAGE, 2.5)]], [[card(6, 2, 17, 14, BACK, 3)], [card(1, 6, 18, 16, PAGE, 3)]], [[card(8, 2, 23, 20, BACK, 4)], [card(1, 8, 25, 22, PAGE, 4)]]), "",
    path(by(n, "M2 13 L5 8 L7.5 11 L9 9.5 L11 13 Z", "M2 17 L6 10 L9 14.5 L11 12 L14 17 Z", "M4 20 L9 11 L12 16 L14 13.5 L17 20 Z", "M4 27 L11 15 L15.5 22 L18 18.5 L23 27 Z"))),
  vector: n => {
    const [a, b, s, w] = by(n, [2, 10, 4, 2], [3, 13, 4, 2], [4, 15, 5, 2.4], [5, 20, 7, 3]), h = s / 2, p = a + h, q = b + h, m = (p + q) / 2;
    const S = n < 24 ? `M${p} ${q} V${m + 2} Q${p} ${m} ${p + 2} ${m} H${q - 2} Q${q} ${m} ${q} ${m - 2} V${p}` : `M${p} ${q} C${p} ${q - (q - p) * .85} ${q} ${p + (q - p) * .85} ${q} ${p}`;
    return outlined(1, [[tile(n)]], "", stroke(S, w) + rect(a, b, s, s, INK, .5) + rect(b, a, s, s, INK, .5));
  },
  layers: n => by(n, layersS(8, 0, 4, 4), layersS(10, 0, 5, 5), layersS(12, 1, 5, 6), layersS(16, 1, 7, 8)),
  model: n => cubeS(n, by(n, 4, 5, 6, 7)),
  archive: archiveS,
};
for (const [k, d] of Object.entries(SOLID)) SMALL[k] = n => outlined(1, [d(n)]);

// ---- 40 px (250 % scaling): the 20 px drawing doubled where it is only straight edges; slants and curves drawn for 40 ----
const page40 = mark => outlined(1, [twiceOf(sheetS(20))], "M24.5 0 V9.5 H34", mark);
const FORTY = {
  doc: () => page40(rect(10, 16, 20, 3, INK, 1) + rect(10, 23, 20, 3, INK, 1) + rect(10, 30, 12, 3, INK, 1)),
  code: () => page40(stroke("M15 19 L10 25 L15 31 M25 19 L30 25 L25 31", 2.8) + stroke("M21.8 17.5 L18.2 32.5", 2.4)),
  pdf: () => page40(twice(pdfS(20))),
  word: () => page40(stroke("M10.5 17.5 L15.2 31.5 L20 21.5 L24.8 31.5 L29.5 17.5", 3.6)),
  sheet: () => page40(grid([9, 17, 25], [15, 21, 27], 6, 4, 1)),
  slides: () => page40(pie(19, 26, 9, 2)),
  anim: () => outlined(1, [twiceOf([card(5, 1, 15, 13, BACK, 2.5)]), twiceOf([card(0, 5, 16, 14, PAGE, 2.5)])], "", twice(path("M2 17 L6 10 L9 14.5 L11 12 L14 17 Z"))),
  vector: () => outlined(1, [twiceOf([tile(20)])], "", stroke("M10.5 29.5 C10.5 13.5 29.5 26.5 29.5 10.5", 3.6) + rect(6, 25, 9, 9, INK, 1) + rect(25, 6, 9, 9, INK, 1)),
  layers: () => layersS(20, 1, 9, 10),
  model: () => cubeS(40, 9),
  archive: () => archiveS(40),
};
for (const [k, d] of Object.entries(SOLID)) FORTY[k] = () => outlined(1, [twiceOf(d(20))]);

// ---- The extension tag, bottom right, at 48 px and up ----
// The letters side by side, 1000 units to the capital height, and how wide they are.
function word(t) {
  let x = 0, s = "";
  [...t].forEach((c, i) => {
    if (i) x += (TAG_KERN[t[i - 1] + c] || 0) + TAG_SPACE;
    s += `<path transform="translate(${x.toFixed(0)} 0)" d="${TAG_GLYPH[c][1]}"/>`; x += TAG_GLYPH[c][0];
  });
  return [s, x];
}
// The box and the capitals stand on whole pixels at 48 and 64, with the same space above and below. A long name gets
// lower letters, 2 px at a time so the space stays even, and is squeezed sideways for the rest.
function tag(ext, n) {
  const small = n < 256, [v, h, caps, pad, r, sw, out] = n === 48 ? [48, 14, 8, 3.5, 3, 1, 0] : n === 64 ? [64, 18, 10, 5, 4, 1, 1] : [256, 72, 38, 22, 16, 5, 6];
  const [letters, w] = word(ext), max = v - 2 * pad - (n === 48 ? 1 : n === 64 ? 2 : 14);
  let ch = caps, sx = 1;
  if (small) { while (max / (w * ch / 1000) < .76) ch -= 2; sx = Math.min(1, max / (w * ch / 1000)); } else ch = Math.min(caps, max / w * 1000);
  const tw = w * ch / 1000 * sx, bw = small ? Math.ceil(tw + 2 * pad) : tw + 2 * pad, x = v - out - bw, y = v - out - h, q = small ? sw / 2 : 0;
  return `<g transform="scale(${256 / v})"><path d="${box(x + q, y + q, bw - 2 * q, h - 2 * q, r)}" fill="${TAG[0]}" stroke="${TAG[2]}" stroke-width="${sw}"/><g fill="${TAG[1]}" transform="translate(${(x + (bw - tw) / 2).toFixed(3)} ${y + (h + ch) / 2}) scale(${(ch * sx / 1000).toFixed(5)} ${ch / 1000})">${letters}</g></g>`;
}

function kindOf(ext) {
  for (const [k, list] of Object.entries(KIND_OF)) if (list.split(" ").includes(ext)) return k;
  return null;
}
// PDF, Word, Excel and PowerPoint have their own symbol on the page; every other document has lines of text.
const DOC_MARK = { pdf: "pdf", word: "docx docm dotx dotm", slides: "pptx pptm ppsx ppsm potx potm", sheet: "xlsx xlsm xltx xltm csv tsv" };
const drawingOf = ext => Object.keys(DOC_MARK).find(k => DOC_MARK[k].split(" ").includes(ext)) || kindOf(ext);

// The icon for `ext` (lower case) at `size` px (16, 20, 24, 32, 40, 48, 64 or 256), as an SVG document.
function iconSvg(ext, size) {
  const k = drawingOf(ext), large = size >= 48, v = large ? 256 : size;
  const body = large ? LARGE[k](size) + tag(ext.toUpperCase(), size) : size === 40 ? FORTY[k]() : SMALL[k](size);
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${v} ${v}">${body}</svg>`;
}
