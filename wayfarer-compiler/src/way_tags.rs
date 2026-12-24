//! What collecting a way reads of its tags, and the attributes many ways
//! share.

use super::*;
use rustc_hash::FxHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

/// A way's tags behind a filter of their keys. Collecting a way asks for
/// about a hundred keys, of which it has a handful, and [`Tags`] searches its
/// strings for each: the filter answers nearly all with a bit test.
pub(crate) struct WayTags<'a> {
    tags: &'a Tags,
    /// The [`key_bit`] of each key present.
    keys: u64,
    /// The first tags, and how many. Going through them, most by the length
    /// of their key alone, finds a key faster than the search, which compares
    /// strings at each step.
    first: [(&'a str, &'a str); FIRST_TAGS],
    first_len: usize,
}

/// Few ways have more tags than this.
const FIRST_TAGS: usize = 16;

impl<'a> WayTags<'a> {
    pub(crate) fn new(tags: &'a Tags) -> Self {
        let mut keys = 0;
        let mut first = [("", ""); FIRST_TAGS];
        for (at, tag) in tags.iter().enumerate() {
            keys |= key_bit(tag.0);
            if let Some(slot) = first.get_mut(at) {
                *slot = tag;
            }
        }
        Self {
            tags,
            keys,
            first,
            first_len: tags.len().min(FIRST_TAGS),
        }
    }

    // Always inlined, so that a literal key's bit is a constant.
    #[inline(always)]
    pub(crate) fn get(&self, key: &str) -> Option<&'a str> {
        if self.keys & key_bit(key) == 0 {
            return None;
        }
        self.find(key)
    }

    fn find(&self, key: &str) -> Option<&'a str> {
        let first = &self.first[..self.first_len];
        match first.iter().find(|(present, _)| *present == key) {
            Some((_, value)) => Some(value),
            None if self.tags.len() > FIRST_TAGS => self.tags.get(key),
            None => None,
        }
    }

    #[inline(always)]
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.tags.iter()
    }
}

impl PbfTagLookup for WayTags<'_> {
    #[inline(always)]
    fn tag(&self, key: &str) -> Option<&str> {
        self.get(key)
    }
}

impl TagLookup for WayTags<'_> {
    #[inline(always)]
    fn value(&self, key: &str) -> Option<&str> {
        self.get(key)
    }
}

/// One of 64 bits for a key, from its length and three of its bytes.
#[inline(always)]
fn key_bit(key: &str) -> u64 {
    let bytes = key.as_bytes();
    let len = bytes.len();
    let byte = |at: usize| if at < len { bytes[at] as u32 } else { 0 };
    let mixed = (len as u32) << 24 | byte(0) << 16 | byte(len / 2) << 8 | byte(len.wrapping_sub(1));
    1 << (mixed.wrapping_mul(0x9E37_79B9) >> 26)
}

/// The topology tag lists and routing values of the ways collected so far,
/// each shared by every way with the same ones: a region's million ways have
/// a few thousand. A collecting thread takes one set for its share of a
/// batch and puts it back, so threads don't wait on each other, and two sets
/// may each hold their own copy ([`SharedLineNetworkBuilder`] keeps one).
#[derive(Default)]
pub(crate) struct WayAttributes {
    topology: SharedValues<[(String, String)]>,
    routing: SharedValues<RoadRoutingAttrs>,
}

/// Values by their hash. Of two values with one hash the later replaces the
/// earlier.
struct SharedValues<T: ?Sized>(FxHashMap<u64, Arc<T>>);

impl<T: ?Sized> Default for SharedValues<T> {
    fn default() -> Self {
        Self(FxHashMap::default())
    }
}

impl<T: ?Sized> SharedValues<T> {
    fn share(
        &mut self,
        hash: u64,
        is_same: impl Fn(&T) -> bool,
        make: impl FnOnce() -> Arc<T>,
    ) -> Arc<T> {
        match self.0.get(&hash) {
            Some(shared) if is_same(shared) => Arc::clone(shared),
            _ => {
                let made = make();
                self.0.insert(hash, Arc::clone(&made));
                made
            }
        }
    }
}

/// The sets of [`WayAttributes`] no thread is using.
#[derive(Default)]
pub(crate) struct WayAttributePool(Mutex<Vec<WayAttributes>>);

impl WayAttributePool {
    pub(crate) fn take(&self) -> PooledWayAttributes<'_> {
        let mut unused = self.0.lock().expect("no thread panics holding the pool");
        PooledWayAttributes {
            pool: self,
            attributes: unused.pop().unwrap_or_default(),
        }
    }
}

/// A set of [`WayAttributes`] on loan; it goes back when dropped.
pub(crate) struct PooledWayAttributes<'a> {
    pool: &'a WayAttributePool,
    pub(crate) attributes: WayAttributes,
}

impl Drop for PooledWayAttributes<'_> {
    fn drop(&mut self) {
        if let Ok(mut unused) = self.pool.0.lock() {
            unused.push(std::mem::take(&mut self.attributes));
        }
    }
}

/// The keys of a way's topology attributes, sorted, as the line network keeps
/// them: its class, `osm_type` and a service road's `subclass`, and the way
/// tags the topology and the graph builder read before the way facts are
/// applied. Those are the plane tags, which keep crossing repair from joining
/// a bridge or tunnel to the road it passes over or under, and the tags the
/// builder derives mode masks and pedestrian squares from, so a way is kept
/// or dropped on the same tags its facts carry.
///
/// These are topology keys, not a vector-tile schema. `class` preserves
/// stable ordering while the source store remains authoritative for complete
/// way tags.
const TOPOLOGY_KEYS: [&str; 18] = [
    "area",
    "bicycle",
    "bridge",
    "class",
    "foot",
    "ford",
    "highway",
    "layer",
    "motor_vehicle",
    "motorcar",
    "motorroad",
    "oneway:bicycle",
    "oneway:foot",
    "osm_type",
    "route",
    "subclass",
    "tunnel",
    "vehicle",
];

impl WayAttributes {
    /// The way's topology attributes ([`TOPOLOGY_KEYS`]).
    pub(crate) fn topology<'a>(
        &mut self,
        tags: &WayTags<'a>,
        class: &'a str,
    ) -> Arc<[(String, String)]> {
        let values = TOPOLOGY_KEYS.map(|key| match key {
            "class" => Some(class),
            "osm_type" => Some("way"),
            "subclass" => (class == "service").then(|| tags.get("service").unwrap_or("service")),
            // `bridge=no`, `tunnel=no` and `ford=no` are the surface.
            "bridge" | "tunnel" | "ford" => tags
                .get(key)
                .filter(|value| !value.is_empty() && *value != "no"),
            _ => tags.get(key),
        });
        let pairs = || {
            TOPOLOGY_KEYS
                .into_iter()
                .zip(values)
                .filter_map(|(key, value)| Some((key, value?)))
        };
        self.topology.share(
            hash_of(&values),
            |shared| {
                shared.len() == values.iter().flatten().count()
                    && shared
                        .iter()
                        .zip(pairs())
                        .all(|(shared, (key, value))| shared.0 == key && shared.1 == value)
            },
            || {
                pairs()
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect()
            },
        )
    }

    /// The way's routing values.
    pub(crate) fn routing(&mut self, tags: &WayTags<'_>, class: &str) -> Arc<RoadRoutingAttrs> {
        let directional_access = match directional_access_from_tags(tags) {
            DirectionalAccess::Both => DirectionalAccessModel::Both,
            DirectionalAccess::Forward => DirectionalAccessModel::Forward,
            DirectionalAccess::Backward => DirectionalAccessModel::Backward,
            DirectionalAccess::Closed => DirectionalAccessModel::Closed,
        };
        let [access, surface, tracktype, smoothness] = [
            tags.get("access"),
            tags.get("surface"),
            tags.get("tracktype"),
            tags.get("smoothness"),
        ];
        let has_ford = tag_is_present(tags, "ford");
        let has_tunnel = tag_is_present(tags, "tunnel");
        self.routing.share(
            hash_of(&(
                class,
                directional_access,
                [access, surface, tracktype, smoothness],
                has_ford,
                has_tunnel,
            )),
            |shared| {
                shared.road_class == class
                    && shared.directional_access == directional_access
                    && shared.access.as_deref() == access
                    && shared.surface.as_deref() == surface
                    && shared.tracktype.as_deref() == tracktype
                    && shared.smoothness.as_deref() == smoothness
                    && shared.has_ford == has_ford
                    && shared.has_tunnel == has_tunnel
            },
            || {
                Arc::new(RoadRoutingAttrs {
                    road_class: class.to_string(),
                    directional_access,
                    access: access.map(ToString::to_string),
                    surface: surface.map(ToString::to_string),
                    tracktype: tracktype.map(ToString::to_string),
                    smoothness: smoothness.map(ToString::to_string),
                    has_ford,
                    has_tunnel,
                    access_restricted: matches!(
                        access,
                        Some("private" | "no" | "permit" | "customers" | "military")
                    ),
                })
            },
        )
    }
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(pairs: &[(&str, &str)]) -> Tags {
        pairs.iter().copied().collect()
    }

    #[test]
    fn way_tags_answer_as_the_tags_do() {
        let tags = tags(&[
            ("highway", "service"),
            ("name", "Długa"),
            ("ü", "x"),
            ("", "empty"),
        ]);
        let way = WayTags::new(&tags);
        // Among the absent keys are some whose bit a present key sets.
        for key in TOPOLOGY_KEYS
            .into_iter()
            .chain(["name", "ü", "", "nam", "names", "n", "surface", "lit"])
        {
            assert_eq!(way.get(key), tags.get(key), "{key}");
            assert_eq!(way.contains_key(key), tags.contains_key(key), "{key}");
        }
        let many = (0..2 * FIRST_TAGS)
            .map(|at| (format!("key{at}"), at.to_string()))
            .collect::<Tags>();
        let way = WayTags::new(&many);
        for key in (0..3 * FIRST_TAGS).map(|at| format!("key{at}")) {
            assert_eq!(way.get(&key), many.get(&key), "{key}");
        }
    }

    #[test]
    fn equal_attributes_are_shared_and_topology_lists_are_sorted() {
        assert!(TOPOLOGY_KEYS.is_sorted());
        let bridge = tags(&[
            ("bridge", "yes"),
            ("highway", "service"),
            ("name", "A"),
            ("tunnel", "no"),
        ]);
        let renamed = tags(&[("bridge", "yes"), ("highway", "service"), ("name", "B")]);
        let alley = tags(&[("highway", "service"), ("service", "alley")]);
        let mut attributes = WayAttributes::default();
        let first = attributes.topology(&WayTags::new(&bridge), "service");
        let expected = [
            ("bridge", "yes"),
            ("class", "service"),
            ("highway", "service"),
            ("osm_type", "way"),
            ("subclass", "service"),
        ];
        assert_eq!(
            *first,
            expected.map(|(key, value)| (key.to_string(), value.to_string()))
        );
        let second = attributes.topology(&WayTags::new(&renamed), "service");
        assert!(Arc::ptr_eq(&first, &second));
        let third = attributes.topology(&WayTags::new(&alley), "service");
        assert_eq!(third[3], ("subclass".to_string(), "alley".to_string()));

        let first = attributes.routing(&WayTags::new(&bridge), "service");
        let second = attributes.routing(&WayTags::new(&renamed), "service");
        assert!(Arc::ptr_eq(&first, &second));
        let gravel = tags(&[("highway", "service"), ("surface", "gravel")]);
        let third = attributes.routing(&WayTags::new(&gravel), "service");
        assert_eq!(third.surface.as_deref(), Some("gravel"));
    }

    #[test]
    fn of_two_values_with_one_hash_each_gets_its_own() {
        let mut shared = SharedValues::<str>::default();
        for value in ["a", "b", "a"] {
            let got = shared.share(7, |other| other == value, || value.into());
            assert_eq!(&*got, value);
        }
    }
}
