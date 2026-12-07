#!/usr/bin/env python3
"""Generate a small CBZ fixture library for CI smoke tests.

Usage: make_fixture.py <output-dir> [--rich] [--mal]

Creates <output-dir>/Sample Manga/vol1.cbz with three solid-gray PNG pages
(named so natural sorting matters) and a ComicInfo.xml, plus a minimal EPUB
beside the library at <output-dir>/../Books/Kurt Vonnegut/book-0001.epub.

--rich adds what the desktop layout's screenshots and e2e scripts need: more
series with coloured cover pages, several chapters each, reading progress,
stored metadata (with `fetched_at` set, so nothing is fetched), and more
books with covers. The default output is unchanged.

--mal (implies --rich) adds a cached MyAnimeList list as a signed-in,
linked device keeps it (.gideon/mal_list.json and mal_state.json): two rich
series are on it (and on the device), five more are not — one with a
cached cover, one ongoing, one whose match is flagged, one with no source
known, one completed — and one dropped series that the Library leaves out.
Nothing in it needs the network.
"""

import json
import os
import struct
import sys
import time
import zipfile
import zlib


def png(width: int, height: int, value: int) -> bytes:
    raw = b"".join(b"\x00" + bytes([value]) * width for _ in range(height))

    def chunk(tag: bytes, data: bytes) -> bytes:
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


def png_rgb(width: int, height: int, top: tuple, bottom: tuple, band: tuple) -> bytes:
    """A vertical gradient from `top` to `bottom` with a solid `band` across
    the upper third and a dark title block: enough to read as a cover."""
    rows = []
    for y in range(height):
        t = y / max(1, height - 1)
        base = bytes(int(a + (b - a) * t) for a, b in zip(top, bottom))
        if height * 0.18 < y < height * 0.30:
            row = bytes(band) * width
        elif height * 0.72 < y < height * 0.80:
            margin = width // 8
            row = base * margin + bytes((20, 20, 20)) * (width - 2 * margin) + base * margin
        else:
            row = base * width
        rows.append(b"\x00" + row)
    raw = b"".join(rows)

    def chunk(tag: bytes, data: bytes) -> bytes:
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


def png_panels(width: int, height: int, panels: list, seed: int) -> bytes:
    """A comic page: white paper with black-bordered flat-colour panels.
    `panels` is a list of (x0, y0, x1, y1) fractions of the page."""
    palette = [(232, 214, 180), (200, 120, 60), (214, 200, 228), (168, 196, 160),
               (184, 204, 226), (232, 200, 168), (150, 170, 200), (220, 170, 150)]
    border = max(2, width // 120)
    rects = []
    for i, (fx0, fy0, fx1, fy1) in enumerate(panels):
        rects.append((int(fx0 * width), int(fy0 * height), int(fx1 * width), int(fy1 * height),
                      palette[(i + seed) % len(palette)]))
    white = bytes((255, 255, 255))
    black = bytes((20, 20, 20))
    rows = []
    for y in range(height):
        row = bytearray(white * width)
        for (x0, y0, x1, y1, c) in rects:
            if y0 <= y < y1:
                if y < y0 + border or y >= y1 - border:
                    row[x0 * 3:x1 * 3] = black * (x1 - x0)
                else:
                    row[x0 * 3:x1 * 3] = black * border + bytes(c) * (x1 - x0 - 2 * border) + black * border
        rows.append(b"\x00" + bytes(row))
    raw = b"".join(rows)

    def chunk(tag: bytes, data: bytes) -> bytes:
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


# Four page layouts, the way a chapter's pages vary.
PANEL_LAYOUTS = [
    [(0.05, 0.04, 0.95, 0.40), (0.05, 0.42, 0.49, 0.70), (0.51, 0.42, 0.95, 0.70), (0.05, 0.72, 0.95, 0.96)],
    [(0.05, 0.04, 0.55, 0.96), (0.57, 0.04, 0.95, 0.50), (0.57, 0.52, 0.95, 0.96)],
    [(0.05, 0.04, 0.95, 0.30), (0.05, 0.32, 0.95, 0.62), (0.05, 0.64, 0.49, 0.96), (0.51, 0.64, 0.95, 0.96)],
    [(0.05, 0.04, 0.49, 0.48), (0.51, 0.04, 0.95, 0.48), (0.05, 0.50, 0.95, 0.96)],
]

# The first chapter of a public-domain novel (Lewis Carroll, 1865), so the
# book reader has real paragraphs to set.
ALICE = [
    "Alice was beginning to get very tired of sitting by her sister on the bank, and of having "
    "nothing to do: once or twice she had peeped into the book her sister was reading, but it had "
    "no pictures or conversations in it, \u201cand what is the use of a book,\u201d thought Alice "
    "\u201cwithout pictures or conversations?\u201d",
    "So she was considering in her own mind (as well as she could, for the hot day made her feel "
    "very sleepy and stupid), whether the pleasure of making a daisy-chain would be worth the "
    "trouble of getting up and picking the daisies, when suddenly a White Rabbit with pink eyes "
    "ran close by her.",
    "There was nothing so very remarkable in that; nor did Alice think it so very much out of the "
    "way to hear the Rabbit say to itself, \u201cOh dear! Oh dear! I shall be late!\u201d (when she "
    "thought it over afterwards, it occurred to her that she ought to have wondered at this, but "
    "at the time it all seemed quite natural); but when the Rabbit actually took a watch out of "
    "its waistcoat-pocket, and looked at it, and then hurried on, Alice started to her feet.",
    "In another moment down went Alice after it, never once considering how in the world she was "
    "to get out again.",
    "The rabbit-hole went straight on like a tunnel for some way, and then dipped suddenly down, "
    "so suddenly that Alice had not a moment to think about stopping herself before she found "
    "herself falling down a very deep well.",
    "Either the well was very deep, or she fell very slowly, for she had plenty of time as she "
    "went down to look about her and to wonder what was going to happen next. First, she tried to "
    "look down and make out what she was coming to, but it was too dark to see anything; then she "
    "looked at the sides of the well, and noticed that they were filled with cupboards and "
    "book-shelves; here and there she saw maps and pictures hung upon pegs.",
    "She took down a jar from one of the shelves as she passed; it was labelled "
    "\u201cORANGE MARMALADE\u201d, but to her great disappointment it was empty: she did not like to "
    "drop the jar for fear of killing somebody underneath, so managed to put it into one of the "
    "cupboards as she fell past it.",
    "\u201cWell!\u201d thought Alice to herself, \u201cafter such a fall as this, I shall think nothing "
    "of tumbling down stairs! How brave they\u2019ll all think me at home! Why, I wouldn\u2019t say "
    "anything about it, even if I fell off the top of the house!\u201d (Which was very likely true.)",
    "Down, down, down. Would the fall never come to an end? \u201cI wonder how many miles I\u2019ve "
    "fallen by this time?\u201d she said aloud. \u201cI must be getting somewhere near the centre of "
    "the earth.\u201d",
]

# (directory, chapters, read through, status, score, genres, cover colours)
RICH_SERIES = [
    ("Harbor Lights", 12, 9, "Publishing", 8.61, ["Drama", "Slice of Life"],
     ((40, 70, 120), (200, 220, 240), (230, 120, 60))),
    ("Iron Orchard", 8, 8, "Finished", 8.12, ["Fantasy", "Adventure"],
     ((60, 90, 40), (210, 230, 180), (240, 200, 60))),
    ("Paper Comet", 6, 2, "Publishing", 7.74, ["Sci-Fi", "Mystery"],
     ((30, 30, 60), (120, 120, 200), (250, 90, 120))),
    ("The Quiet Kitchen", 10, 0, "Publishing", 8.03, ["Comedy", "Gourmet"],
     ((150, 60, 40), (250, 220, 190), (60, 140, 120))),
    ("Northbound", 5, 5, "Finished", 7.40, ["Action"],
     ((90, 90, 90), (230, 230, 230), (200, 40, 40))),
    ("Glasswing", 7, 3, "On Hiatus", 8.88, ["Romance", "Fantasy"],
     ((110, 40, 110), (240, 200, 240), (80, 200, 220))),
    ("Lantern Street", 4, 1, "Publishing", None, [],
     ((160, 120, 30), (250, 240, 200), (40, 60, 120))),
]

RICH_BOOKS = [
    ("Ada Marsh", "The Long Field", (60, 100, 70)),
    ("Tomas Reyes", "Salt and Iron", (120, 50, 40)),
    ("Ines Okafor", "A Map of Small Rooms", (40, 60, 110)),
]


def epub(path: str, title: str, author: str, cover: bytes = b"", paragraphs: list = ()) -> None:
    container = (
        '<?xml version="1.0"?><container version="1.0" '
        'xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles>'
        '<rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>'
        "</rootfiles></container>"
    )
    cover_item = (
        '<item id="cover" href="Images/cover.png" media-type="image/png" properties="cover-image"/>'
        if cover
        else ""
    )
    opf = (
        '<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" '
        'xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata>'
        f"<dc:title>{title}</dc:title><dc:creator>{author}</dc:creator>"
        "</metadata><manifest>"
        '<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>'
        '<item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>'
        f"{cover_item}"
        '</manifest><spine><itemref idref="c1"/></spine></package>'
    )
    nav = (
        '<html xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol>'
        '<li><a href="ch1.xhtml">One</a></li></ol></nav></body></html>'
    )
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml", container)
        z.writestr("OEBPS/content.opf", opf)
        z.writestr("OEBPS/nav.xhtml", nav)
        body = "".join(f"<p>{p}</p>" for p in paragraphs) or "<p>Chapter one.</p>"
        heading = "Chapter I. Down the Rabbit-Hole" if paragraphs else title
        z.writestr("OEBPS/ch1.xhtml", f"<html><body><h1>{heading}</h1>{body}</body></html>")
        if cover:
            z.writestr("OEBPS/Images/cover.png", cover)


def rich(out_dir: str) -> None:
    now = int(time.time())
    progress = {}
    last_opened = {}
    index = {}
    for n, (name, chapters, read, status, score, genres, (top, bottom, band)) in enumerate(RICH_SERIES):
        series_dir = os.path.join(out_dir, name)
        os.makedirs(series_dir, exist_ok=True)
        cover = png_rgb(200, 300, top, bottom, band)
        pages = [png_panels(300, 450, layout, n + i) for i, layout in enumerate(PANEL_LAYOUTS)]
        downloaded = {}
        for ch in range(1, chapters + 1):
            file = f"Chapter {ch}.cbz"
            with zipfile.ZipFile(os.path.join(series_dir, file), "w") as z:
                if name == "Glasswing":
                    # A right-to-left manga, as its ComicInfo says.
                    z.writestr("ComicInfo.xml", "<ComicInfo><Manga>YesAndRightToLeft</Manga></ComicInfo>")
                z.writestr("001.png", cover if ch == 1 else pages[ch % len(pages)])
                for page in range(2, 15):
                    z.writestr(f"{page:03}.png", pages[(page + ch) % len(pages)])
            downloaded[f"ch-{ch}"] = file
            key = f"{name}/{file}"
            # Chapters before `read` are finished; `read` itself is part-way.
            ago = 3_600 * (n * 20 + (chapters - ch) + 1)
            if ch < read or (ch == read and read == chapters):
                progress[key] = {"current_page": 13, "total_pages": 14, "last_read_at": now - ago}
            elif ch == read:
                progress[key] = {"current_page": 5, "total_pages": 14, "last_read_at": now - ago}
                last_opened[name] = key
        meta = {"genres": genres, "fetched_at": now}
        if score is not None:
            meta["score"] = score
            meta["rank"] = 100 + n * 37
        if status:
            meta["status"] = status
        index[name] = {
            "source_id": "fixture.source",
            "source_name": "Fixture Source",
            "manga_id": f"m{n}",
            "manga_title": name,
            "downloaded": downloaded,
            "meta": meta,
        }
    gideon = os.path.join(out_dir, ".gideon")
    os.makedirs(gideon, exist_ok=True)
    with open(os.path.join(gideon, "progress.json"), "w") as f:
        json.dump({"progress": progress, "last_opened": last_opened}, f)
    with open(os.path.join(gideon, "series.json"), "w") as f:
        json.dump({"series": index}, f)
    print(f"rich fixture: {len(RICH_SERIES)} series in {out_dir}")

    books_root = os.path.join(os.path.dirname(out_dir.rstrip("/")), "Books")
    places = {}
    for i, (author, title, color) in enumerate(RICH_BOOKS):
        d = os.path.join(books_root, author)
        os.makedirs(d, exist_ok=True)
        light = tuple(min(255, c + 150) for c in color)
        name = title.lower().replace(" ", "-") + ".epub"
        epub(os.path.join(d, name), title, author, png_rgb(200, 300, color, light, (240, 240, 230)),
             ALICE * 3 if i == 0 else ())
        if i == 0:
            places[f"{author}/{name}"] = {
                "chapter": 0, "block": 3, "line": 0, "chapters": 1, "updated_at": now - 7_200,
            }
    with open(os.path.join(books_root, ".gideon-places.json"), "w") as f:
        json.dump({"places": places}, f)
    print(f"rich fixture: {len(RICH_BOOKS)} more books in {books_root}")


# (mal_id, title, chapters read, chapters (0 = ongoing), status, source series or None)
MAL_ENTRIES = [
    (9001, "Harbor Lights", 8, 12, "reading", None),  # on the device
    (9002, "Iron Orchard", 8, 8, "completed", None),  # on the device
    (9101, "Tidewater Saga", 12, 40, "reading", "Tidewater Saga"),
    (9102, "Cinder Road", 57, 0, "reading", "Cinder Road"),
    (9103, "Moth and Lantern", 3, 24, "on_hold", "Moth and Lantern"),
    (9104, "Second Spring", 0, 18, "plan_to_read", None),
    (9105, "The Long Winter Garden", 31, 31, "completed", "The Long Winter Garden"),
    (9106, "Left Behind", 2, 10, "dropped", None),
]
LOCAL_MAL_IDS = {"Harbor Lights": 9001, "Iron Orchard": 9002}
# MAL's English title and synonyms, which a source search falls back to.
MAL_ALT_TITLES = {9101: ["The Tide Saga"]}


def mal(out_dir: str) -> None:
    gideon = os.path.join(out_dir, ".gideon")
    # The two local series carry their MyAnimeList id, as a metadata match
    # would have stored it.
    path = os.path.join(gideon, "series.json")
    with open(path) as f:
        index = json.load(f)
    for name, mal_id in LOCAL_MAL_IDS.items():
        index["series"][name]["meta"]["mal_id"] = mal_id
    with open(path, "w") as f:
        json.dump(index, f)
    entries = [
        {"mal_id": i, "title": t, "chapters_read": r, "status": st, "score": 0,
         "num_chapters": n, "alt_titles": MAL_ALT_TITLES.get(i, [])}
        for i, t, r, n, st, _ in MAL_ENTRIES
    ]
    with open(os.path.join(gideon, "mal_list.json"), "w") as f:
        json.dump(entries, f)
    origins = [
        {"series": src, "mal_id": i, "source_id": "fixture.source",
         "source_name": "Fixture Source", "manga_id": f"mal-{i}", "manga_title": t}
        for i, t, _, _, _, src in MAL_ENTRIES if src
    ]
    # "Moth and Lantern" rests on a low-confidence automatic match.
    matches = {
        "Moth and Lantern": {"series": "Moth and Lantern", "mal_id": 9103,
                             "user": False, "flagged": True},
    }
    state = {"last_synced": int(time.time()) - 600, "baselined": True, "linked": True,
             "matches": matches, "origins": origins}
    with open(os.path.join(gideon, "mal_state.json"), "w") as f:
        json.dump(state, f)
    # A cover MyAnimeList served for one of them, cached by an earlier sync.
    covers = os.path.join(gideon, "mal_covers")
    os.makedirs(covers, exist_ok=True)
    with open(os.path.join(covers, "9101.img"), "wb") as f:
        f.write(png_rgb(200, 300, (30, 80, 100), (160, 210, 220), (240, 190, 80)))
    print(f"mal fixture: {len(MAL_ENTRIES)} MyAnimeList entries in {gideon}")


def main() -> None:
    out_dir = sys.argv[1]
    manga_dir = os.path.join(out_dir, "Sample Manga")
    os.makedirs(manga_dir, exist_ok=True)

    comic_info = (
        "<ComicInfo>"
        "<Series>Sample Manga</Series>"
        "<Title>Chapter 1</Title>"
        "<Number>1</Number>"
        "</ComicInfo>"
    )

    with zipfile.ZipFile(os.path.join(manga_dir, "vol1.cbz"), "w") as z:
        z.writestr("ComicInfo.xml", comic_info)
        # Deliberately unsorted names: natural order should yield 1, 2, 10.
        for page_number, gray in [(10, 0), (2, 128), (1, 255)]:
            z.writestr(f"page{page_number}.png", png(60, 90, gray))

    print(f"fixture written to {manga_dir}/vol1.cbz")

    # A book beside the manga: Books/<Author>/<Title>.epub, the layout gideon
    # writes for OPDS downloads and phone sends. Its metadata names it; the
    # file name deliberately does not, so a title in the output proves the
    # EPUB was actually opened and its OPF read on the target architecture.
    books_dir = os.path.join(os.path.dirname(out_dir.rstrip("/")), "Books", "Kurt Vonnegut")
    os.makedirs(books_dir, exist_ok=True)
    container = (
        '<?xml version="1.0"?><container version="1.0" '
        'xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles>'
        '<rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>'
        "</rootfiles></container>"
    )
    opf = (
        '<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" '
        'xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata>'
        "<dc:title>Slaughterhouse-Five</dc:title><dc:creator>Kurt Vonnegut</dc:creator>"
        "</metadata><manifest>"
        '<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>'
        '<item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>'
        '<item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>'
        '</manifest><spine><itemref idref="c1"/><itemref idref="c2"/></spine></package>'
    )
    nav = (
        '<html xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol>'
        '<li><a href="ch1.xhtml">One</a></li><li><a href="ch2.xhtml">Two</a></li>'
        "</ol></nav></body></html>"
    )
    epub_path = os.path.join(books_dir, "book-0001.epub")
    with zipfile.ZipFile(epub_path, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml", container)
        z.writestr("OEBPS/content.opf", opf)
        z.writestr("OEBPS/nav.xhtml", nav)
        z.writestr(
            "OEBPS/ch1.xhtml",
            "<html><head><style>p{x:y}</style></head><body><h1>One</h1>"
            "<p>All this happened, more or less.</p><p>So it goes.</p></body></html>",
        )
        z.writestr(
            "OEBPS/ch2.xhtml",
            "<html><body><h1>Two</h1><p>Listen: Billy Pilgrim has come unstuck in time.</p>"
            '<img src="Images/plate.png" alt="plate"/></body></html>',
        )
        # An illustration, so the reader's image path is exercised on the
        # target too (decoded, scaled, drawn).
        z.writestr("OEBPS/Images/plate.png", png(120, 80, 64))
    print(f"fixture written to {epub_path}")

    if "--rich" in sys.argv[2:] or "--mal" in sys.argv[2:]:
        rich(out_dir)
    if "--mal" in sys.argv[2:]:
        mal(out_dir)


if __name__ == "__main__":
    main()
