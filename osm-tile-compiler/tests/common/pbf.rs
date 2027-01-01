//! Writes small synthetic PBF files for the end-to-end tests, at the
//! versions osm-pbf-ingest reads with.
use osmpbfreader::fileformat::{Blob, BlobHeader};
use osmpbfreader::osmformat::relation::MemberType;
use osmpbfreader::osmformat::{
    DenseNodes, HeaderBBox, HeaderBlock, PrimitiveBlock, PrimitiveGroup, Relation, StringTable, Way,
};
use protobuf::Message;
use std::path::Path;

/// A PBF frame: big-endian length, `BlobHeader`, uncompressed blob.
fn frame(blob_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut blob = Blob::new();
    blob.set_raw(payload.to_vec());
    blob.set_raw_size(payload.len() as i32);
    let blob = blob.write_to_bytes().unwrap();
    let mut header = BlobHeader::new();
    header.set_type(blob_type.into());
    header.set_datasize(blob.len() as i32);
    let header = header.write_to_bytes().unwrap();
    let mut out = (header.len() as u32).to_be_bytes().to_vec();
    out.extend(header);
    out.extend(blob);
    out
}

/// Interns strings for a block's string table; index 0 is the empty string.
#[derive(Default)]
struct Strings(Vec<String>);

impl Strings {
    fn index(&mut self, s: &str) -> u32 {
        if self.0.is_empty() {
            self.0.push(String::new());
        }
        let at = self.0.iter().position(|t| t == s).unwrap_or_else(|| {
            self.0.push(s.into());
            self.0.len() - 1
        });
        at as u32
    }

    fn block(mut self, group: PrimitiveGroup) -> Vec<u8> {
        self.index("");
        let mut table = StringTable::new();
        table.s = self.0.into_iter().map(String::into_bytes).collect();
        let mut block = PrimitiveBlock::new();
        block.stringtable = Some(table).into();
        block.primitivegroup.push(group);
        block.write_to_bytes().unwrap()
    }
}

pub type Tags<'a> = &'a [(&'a str, &'a str)];

/// A relation's members, as (way ID, role); with the role `subarea`, the ID
/// is a relation's.
pub type Members<'a> = &'a [(i64, &'a str)];

/// Writes a sorted PBF with dense nodes `(id, lon, lat, tags)`, ways
/// `(id, nodes, tags)` and relations `(id, members, tags)`, its
/// header box from `west` to `east`.
pub fn write_pbf(
    path: &Path,
    [west, south, east, north]: [f64; 4],
    nodes: &[(i64, f64, f64, Tags)],
    ways: &[(i64, &[i64], Tags)],
    relations: &[(i64, Members, Tags)],
) {
    let nano = |degrees: f64| (degrees * 1e9).round() as i64;
    let mut bbox = HeaderBBox::new();
    bbox.set_left(nano(west));
    bbox.set_right(nano(east));
    bbox.set_top(nano(north));
    bbox.set_bottom(nano(south));
    let mut header = HeaderBlock::new();
    header.bbox = Some(bbox).into();
    header.required_features = vec!["OsmSchema-V0.6".into(), "DenseNodes".into()];
    header.optional_features = vec!["Sort.Type_then_ID".into()];
    let mut bytes = frame("OSMHeader", &header.write_to_bytes().unwrap());

    let mut strings = Strings::default();
    let mut dense = DenseNodes::new();
    let (mut id, mut lat, mut lon) = (0, 0, 0);
    for &(node, x, y, tags) in nodes {
        // Units of 100 nanodegrees, the default granularity.
        let (x, y) = ((x * 1e7).round() as i64, (y * 1e7).round() as i64);
        dense.id.push(node - id);
        dense.lon.push(x - lon);
        dense.lat.push(y - lat);
        (id, lon, lat) = (node, x, y);
        for (key, value) in tags {
            dense.keys_vals.push(strings.index(key) as i32);
            dense.keys_vals.push(strings.index(value) as i32);
        }
        dense.keys_vals.push(0);
    }
    let mut group = PrimitiveGroup::new();
    group.dense = Some(dense).into();
    bytes.extend(frame("OSMData", &strings.block(group)));

    let mut strings = Strings::default();
    let mut group = PrimitiveGroup::new();
    for &(way, refs, tags) in ways {
        let mut encoded = Way::new();
        encoded.set_id(way);
        for (key, value) in tags {
            encoded.keys.push(strings.index(key));
            encoded.vals.push(strings.index(value));
        }
        let mut last = 0;
        for &node in refs {
            encoded.refs.push(node - last);
            last = node;
        }
        group.ways.push(encoded);
    }
    bytes.extend(frame("OSMData", &strings.block(group)));

    if !relations.is_empty() {
        let mut strings = Strings::default();
        let mut group = PrimitiveGroup::new();
        for &(id, members, tags) in relations {
            let mut encoded = Relation::new();
            encoded.set_id(id);
            for (key, value) in tags {
                encoded.keys.push(strings.index(key));
                encoded.vals.push(strings.index(value));
            }
            let mut last = 0;
            for &(way, role) in members {
                encoded.memids.push(way - last);
                last = way;
                encoded.roles_sid.push(strings.index(role) as i32);
                let kind = match role {
                    "subarea" => MemberType::RELATION,
                    _ => MemberType::WAY,
                };
                encoded.types.push(kind.into());
            }
            group.relations.push(encoded);
        }
        bytes.extend(frame("OSMData", &strings.block(group)));
    }
    std::fs::write(path, bytes).unwrap();
}

/// A 5 by 5 grid of cafes a tenth of a degree apart, which the parts are
/// balanced by, and over it: a road from edge to edge with a node at either
/// end only, a forest (a closed way) and a lake (two ways) around the middle,
/// and roads in several routes, among relations that move the binary search
/// deciding the routes' order.
#[allow(dead_code)] // Only the tests that split use it.
pub fn write_wide_extract(path: &Path) {
    const CAFE: Tags = &[("amenity", "cafe"), ("name", "Cafe")];
    let mut nodes: Vec<(i64, f64, f64, Tags)> = Vec::new();
    for column in 0..5 {
        for row in 0..5 {
            let id = 1 + column * 5 + row;
            let at = |step: i64| step as f64 / 10.0;
            nodes.push((id, 20.0 + at(column), 50.0 + at(row), CAFE));
        }
    }
    nodes.extend([
        (100, 19.99, 50.201, &[] as Tags),
        (101, 20.41, 50.203, &[]),
        (110, 20.01, 50.01, &[]),
        (111, 20.39, 50.01, &[]),
        (112, 20.39, 50.39, &[]),
        (113, 20.01, 50.39, &[]),
        (120, 20.02, 50.02, &[]),
        (121, 20.38, 50.02, &[]),
        (122, 20.38, 50.38, &[]),
        (123, 20.02, 50.38, &[]),
    ]);
    // Short roads near every cafe, each in two or three hiking routes.
    let roads: Vec<[i64; 2]> = (0..25).map(|n| [200 + 2 * n, 201 + 2 * n]).collect();
    for (at, road) in roads.iter().enumerate() {
        let (_, longitude, latitude, _) = nodes[at];
        nodes.push((road[0], longitude + 0.001, latitude + 0.001, &[]));
        nodes.push((road[1], longitude + 0.004, latitude + 0.002, &[]));
    }
    let mut ways: Vec<(i64, &[i64], Tags)> = vec![
        (
            1,
            &[100, 101],
            &[("highway", "primary"), ("name", "Long Road")],
        ),
        (2, &[110, 111, 112, 113, 110], &[("landuse", "forest")]),
        (3, &[120, 121, 122], &[]),
        (4, &[122, 123, 120], &[]),
    ];
    for (at, road) in roads.iter().enumerate() {
        ways.push((
            10 + at as i64,
            road,
            &[("highway", "path"), ("name", "Path")],
        ));
    }
    let members = |keep: &dyn Fn(i64) -> bool| -> Vec<(i64, &str)> {
        (0..25)
            .filter(|n| keep(*n))
            .map(|n| (10 + n, ""))
            .chain([(1, "")])
            .collect()
    };
    let (all, even, third) = (
        members(&|_| true),
        members(&|n| n % 2 == 0),
        members(&|n| n % 3 != 0),
    );
    // Without a ref, only the membership search orders them.
    let route = |name: &'static str| {
        [
            ("type", "route"),
            ("route", "hiking"),
            ("network", "lwn"),
            ("name", name),
        ]
    };
    let (a, b, c) = (route("A"), route("B"), route("C"));
    write_pbf(
        path,
        [19.9, 49.9, 20.5, 50.5],
        &nodes,
        &ways,
        &[
            (
                1,
                &[(3, "outer"), (4, "outer")],
                &[
                    ("type", "multipolygon"),
                    ("natural", "water"),
                    ("name", "Big Lake"),
                ],
            ),
            (2, &all, &a),
            (3, &even, &b),
            (4, &third, &c),
        ],
    );
}
