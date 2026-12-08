//! `with_*` setters for request types, so that hosts build requests through
//! constructors and setters rather than struct literals, which stop
//! compiling once the request types are `#[non_exhaustive]`.

/// Implements `with_*` setters on a request type: each sets one field and
/// returns the request, for chaining.
///
/// ```
/// # use std::collections::BTreeSet;
/// # use wayfarer_package::with_setters;
/// #[derive(Default)]
/// pub struct Request {
///     pub limit: u32,
///     pub heading_deg: Option<u16>,
///     pub label: Option<String>,
///     pub edge_ids: BTreeSet<u64>,
///     pub name: String,
/// }
///
/// with_setters!(Request {
///     with_limit(limit: u32),
///     /// A heading, in degrees from north.
///     with_heading_deg(heading_deg: Some(u16)),
///     with_label(label: Some(impl Into<String>)),
///     with_edge_ids(edge_ids: impl IntoIterator<Item = u64>),
///     with_name(name: impl Into<String>),
/// });
///
/// let request = Request::default()
///     .with_limit(3)
///     .with_heading_deg(90)
///     .with_label("north")
///     .with_edge_ids([7, 3])
///     .with_name("team");
/// assert_eq!(request.limit, 3);
/// assert_eq!(request.heading_deg, Some(90));
/// assert_eq!(request.label.as_deref(), Some("north"));
/// assert_eq!(request.edge_ids, BTreeSet::from([3, 7]));
/// assert_eq!(request.name, "team");
/// ```
///
/// The forms of a setter's argument:
///
/// - `field: T` takes the field's type (integer literals keep working);
/// - `field: impl Into<T>` anything that converts into it (a `&str` for a
///   `String`, a value or `None` for an `Option` of a struct);
/// - `field: impl IntoIterator<Item = T>` anything iterable, collected into
///   the field (a `Vec`, a set or a map);
/// - `field: Some(T)` and `field: Some(impl Into<T>)` a value for an
///   `Option` field, which the setter wraps in `Some`.
#[macro_export]
#[doc(hidden)]
macro_rules! with_setters {
    ($type:ty { $($items:tt)* }) => {
        impl $type {
            $crate::with_setters!(@items $($items)*);
        }
    };
    (@items) => {};
    (@items $(#[$attr:meta])* $setter:ident($field:ident: impl Into<$value:ty>) $(, $($rest:tt)*)?) => {
        #[doc = concat!("Sets [`", stringify!($field), "`](Self::", stringify!($field), ").")]
        $(#[$attr])*
        #[must_use]
        pub fn $setter(mut self, $field: impl Into<$value>) -> Self {
            self.$field = $field.into();
            self
        }
        $crate::with_setters!(@items $($($rest)*)?);
    };
    (@items $(#[$attr:meta])* $setter:ident($field:ident: impl IntoIterator<Item = $item:ty>) $(, $($rest:tt)*)?) => {
        #[doc = concat!("Sets [`", stringify!($field), "`](Self::", stringify!($field), ").")]
        $(#[$attr])*
        #[must_use]
        pub fn $setter(mut self, $field: impl IntoIterator<Item = $item>) -> Self {
            self.$field = $field.into_iter().collect();
            self
        }
        $crate::with_setters!(@items $($($rest)*)?);
    };
    (@items $(#[$attr:meta])* $setter:ident($field:ident: Some(impl Into<$value:ty>)) $(, $($rest:tt)*)?) => {
        #[doc = concat!("Sets [`", stringify!($field), "`](Self::", stringify!($field), ").")]
        $(#[$attr])*
        #[must_use]
        pub fn $setter(mut self, $field: impl Into<$value>) -> Self {
            self.$field = Some($field.into());
            self
        }
        $crate::with_setters!(@items $($($rest)*)?);
    };
    (@items $(#[$attr:meta])* $setter:ident($field:ident: Some($value:ty)) $(, $($rest:tt)*)?) => {
        #[doc = concat!("Sets [`", stringify!($field), "`](Self::", stringify!($field), ").")]
        $(#[$attr])*
        #[must_use]
        pub fn $setter(mut self, $field: $value) -> Self {
            self.$field = Some($field);
            self
        }
        $crate::with_setters!(@items $($($rest)*)?);
    };
    (@items $(#[$attr:meta])* $setter:ident($field:ident: $value:ty) $(, $($rest:tt)*)?) => {
        #[doc = concat!("Sets [`", stringify!($field), "`](Self::", stringify!($field), ").")]
        $(#[$attr])*
        #[must_use]
        pub fn $setter(mut self, $field: $value) -> Self {
            self.$field = $field;
            self
        }
        $crate::with_setters!(@items $($($rest)*)?);
    };
}
