//! `arx sort`: write a copy of the file with every `AR-PACKAGE` and every
//! package-level element sorted by `SHORT-NAME`, to stdout or to a file.
//! The input file is never modified.
//!
//! Nothing ever moves to a different package: only siblings inside the same
//! `AR-PACKAGES` or the same package-level `ELEMENTS` block are reordered.
//! Anything nested *inside* an element (ports, record elements, operation
//! arguments, ...) keeps its order, because that order can be semantically
//! relevant.
//!
//! The file is read into memory exactly once. A single zero-copy scan over
//! that buffer records only byte offsets (no names, tags or paths are
//! copied), then the output is streamed out as raw slices of the original
//! bytes in sorted order — no re-serialisation.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};

use quick_xml::events::Event;
use quick_xml::Reader;

const NONE: u32 = u32::MAX;

/// One sortable entry: an `AR-PACKAGE` inside `AR-PACKAGES`, or a direct
/// child of a package's `ELEMENTS`. All fields are byte offsets into the
/// source file.
struct Item {
    /// Start of the whitespace/comments preceding this item (end of the
    /// previous sibling, or of the container's opening tag). This gap moves
    /// together with the item, so indentation and a leading comment stay
    /// attached to it.
    lead: usize,
    start: usize,
    end: usize,
    /// Byte range of the trimmed `SHORT-NAME` text (`(0, 0)` if unnamed).
    name: (usize, usize),
    /// For packages: its own `ELEMENTS` / `AR-PACKAGES` groups, in file order.
    groups: [u32; 2],
}

/// One sortable container: an `AR-PACKAGES` or a package-level `ELEMENTS`.
struct Group {
    /// Offset just past the container's opening tag.
    content_start: usize,
    /// Offset just past the last item (everything after is copied verbatim).
    tail: usize,
    items: Vec<u32>,
}

struct Index {
    items: Vec<Item>,
    groups: Vec<Group>,
    root: [u32; 2],
}

struct OpenItem {
    depth: usize,
    idx: u32,
    group: u32,
    is_package: bool,
}

/// Parse arguments after `sort`: `<file.arxml> [-o <out.arxml>]` (the
/// option may also come first). Returns `(input, output)`, or `None` on
/// anything else.
pub fn parse_sort_args(args: &[String]) -> Option<(String, Option<String>)> {
    let mut input = None;
    let mut output = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "-o" || arg == "--output" {
            if output.is_some() {
                return None;
            }
            output = Some(it.next()?.clone());
        } else if arg.starts_with('-') || input.is_some() {
            return None;
        } else {
            input = Some(arg.clone());
        }
    }
    Some((input?, output))
}

/// Write a sorted copy of `input` to `output`, or to stdout if `output` is
/// `None`. `input` itself is never modified.
pub fn cmd_sort(input: &str, output: Option<&str>) {
    let raw = fs::read(input).unwrap_or_else(|e| {
        eprintln!("Error opening file '{}': {}", input, e);
        std::process::exit(1);
    });

    let mut index = scan(&raw);

    let items = &index.items;
    for group in &mut index.groups {
        // Stable, so entries with equal names keep their original order.
        group.items.sort_by(|a, b| {
            let (a, b) = (items[*a as usize].name, items[*b as usize].name);
            raw[a.0..a.1].cmp(&raw[b.0..b.1])
        });
    }

    let result = match output {
        Some(path) => File::create(path).and_then(|f| write_sorted(f, &raw, &index)),
        None => write_sorted(io::stdout().lock(), &raw, &index),
    };
    if let Err(e) = result {
        // A closed pipe (e.g. `arx sort f.arxml | head`) is not an error.
        if e.kind() == io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        eprintln!("Cannot write to '{}': {}", output.unwrap_or("<stdout>"), e);
        std::process::exit(1);
    }
}

fn write_sorted<W: Write>(out: W, raw: &[u8], index: &Index) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(1 << 20, out);
    emit(&mut out, raw, index, 0, raw.len(), &index.root)?;
    out.flush()
}

/// Writes `raw[lo..hi]`, with the items of every group in `groups` (which
/// all lie inside that range, in file order) emitted in their sorted order.
fn emit<W: Write>(
    out: &mut W,
    raw: &[u8],
    index: &Index,
    lo: usize,
    hi: usize,
    groups: &[u32; 2],
) -> io::Result<()> {
    let mut cursor = lo;
    for &g in groups.iter().filter(|&&g| g != NONE) {
        let group = &index.groups[g as usize];
        out.write_all(&raw[cursor..group.content_start])?;
        for &i in &group.items {
            let item = &index.items[i as usize];
            if item.groups == [NONE, NONE] {
                out.write_all(&raw[item.lead..item.end])?;
            } else {
                out.write_all(&raw[item.lead..item.start])?;
                emit(out, raw, index, item.start, item.end, &item.groups)?;
            }
        }
        cursor = group.tail;
    }
    out.write_all(&raw[cursor..hi])
}

/// Single zero-copy pass over the file: records the byte offsets of every
/// `AR-PACKAGE` and every direct child of a package's `ELEMENTS`, grouped by
/// the container they live in.
fn scan(raw: &[u8]) -> Index {
    // trim_text stays off: offsets must be exact.
    let mut xml = Reader::from_reader(raw);

    let mut items: Vec<Item> = Vec::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut root = [NONE, NONE];
    // Currently open sortable containers as (depth, group index), and
    // currently open items. Both mirror package nesting only, so they stay
    // tiny no matter how deep the XML inside an element goes.
    let mut open_groups: Vec<(usize, u32)> = Vec::new();
    let mut open_items: Vec<OpenItem> = Vec::new();
    let mut want_name = false;
    let mut depth: usize = 0;

    loop {
        let before = xml.buffer_position() as usize;
        let event = xml.read_event();
        let after = xml.buffer_position() as usize;

        match event {
            Ok(Event::Start(ref e)) => {
                depth += 1;
                let tag = e.local_name();
                let tag = tag.as_ref();
                let parent_group = open_groups.last().filter(|g| g.0 + 1 == depth).map(|g| g.1);
                let parent_item = open_items.last().filter(|i| i.depth + 1 == depth);

                if let Some(g) = parent_group {
                    // Direct child of a sortable container: a new item.
                    let group = &mut groups[g as usize];
                    let idx = items.len() as u32;
                    group.items.push(idx);
                    items.push(Item {
                        lead: group.tail,
                        start: before,
                        end: 0,
                        name: (0, 0),
                        groups: [NONE, NONE],
                    });
                    open_items.push(OpenItem {
                        depth,
                        idx,
                        group: g,
                        is_package: tag == b"AR-PACKAGE",
                    });
                } else if tag == b"SHORT-NAME" {
                    if let Some(item) = parent_item {
                        want_name = items[item.idx as usize].name == (0, 0);
                    }
                } else if tag == b"AR-PACKAGES" || tag == b"ELEMENTS" {
                    // Sortable only as the root AR-PACKAGES or directly
                    // inside a package — an element's own ELEMENTS (e.g. of
                    // an APPLICATION-RECORD-DATA-TYPE) is left alone.
                    let slot = match parent_item {
                        Some(item) if item.is_package => {
                            items[item.idx as usize].groups.iter_mut().find(|s| **s == NONE)
                        }
                        None if open_items.is_empty() && tag == b"AR-PACKAGES" => {
                            root.iter_mut().find(|s| **s == NONE)
                        }
                        _ => None,
                    };
                    if let Some(slot) = slot {
                        *slot = groups.len() as u32;
                        open_groups.push((depth, *slot));
                        groups.push(Group { content_start: after, tail: after, items: Vec::new() });
                    }
                }
            }
            Ok(Event::Empty(_)) => {
                // A self-closing direct child of a container: unnamed item.
                if let Some(&(_, g)) = open_groups.last().filter(|g| g.0 == depth) {
                    let group = &mut groups[g as usize];
                    group.items.push(items.len() as u32);
                    items.push(Item {
                        lead: group.tail,
                        start: before,
                        end: after,
                        name: (0, 0),
                        groups: [NONE, NONE],
                    });
                    group.tail = after;
                }
            }
            Ok(Event::Text(_)) => {
                if want_name {
                    want_name = false;
                    if let Some(item) = open_items.last() {
                        let text = &raw[before..after];
                        let s = before + (text.len() - text.trim_ascii_start().len());
                        let e = s + text.trim_ascii().len();
                        items[item.idx as usize].name = (s, e);
                    }
                }
            }
            Ok(Event::End(_)) => {
                want_name = false;
                if open_items.last().is_some_and(|i| i.depth == depth) {
                    let item = open_items.pop().unwrap();
                    items[item.idx as usize].end = after;
                    groups[item.group as usize].tail = after;
                } else if open_groups.last().is_some_and(|g| g.0 == depth) {
                    open_groups.pop();
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                eprintln!("XML parse error: {}", e);
                std::process::exit(1);
            }
            _ => {}
        }
    }

    Index { items, groups, root }
}
