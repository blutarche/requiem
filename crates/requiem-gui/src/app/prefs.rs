//! What the window keeps between launches, in the app's user defaults.

use objc2_foundation::{NSString, NSUserDefaults};

use crate::vm::{Appearance, HomeLayout, LibrarySort, ServiceFilter};

const SERVICE_FILTER: &str = "serviceFilter";
const LIBRARY_SORT: &str = "librarySort";
const APPEARANCE: &str = "appearance";
const HOME_LAYOUT: &str = "homeLayout";

/// The saved service filter; All when none is saved or the value is unknown.
pub fn service_filter() -> ServiceFilter {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(SERVICE_FILTER))
        .map_or(ServiceFilter::All, |v| {
            ServiceFilter::from_key(&v.to_string())
        })
}

pub fn save_service_filter(filter: ServiceFilter) {
    let value = NSString::from_str(filter.key());
    // SAFETY: the value is an NSString, which user defaults can hold.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&value), &NSString::from_str(SERVICE_FILTER));
    }
}

/// The saved Library sort; Recent when none is saved or the value is unknown.
pub fn library_sort() -> LibrarySort {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(LIBRARY_SORT))
        .map_or(LibrarySort::Recent, |v| {
            LibrarySort::from_key(&v.to_string())
        })
}

pub fn save_library_sort(sort: LibrarySort) {
    let value = NSString::from_str(sort.key());
    // SAFETY: the value is an NSString, which user defaults can hold.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&value), &NSString::from_str(LIBRARY_SORT));
    }
}

/// The saved appearance; System when none is saved or the value is unknown.
pub fn appearance() -> Appearance {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(APPEARANCE))
        .map_or(Appearance::System, |v| Appearance::from_key(&v.to_string()))
}

pub fn save_appearance(appearance: Appearance) {
    let value = NSString::from_str(appearance.key());
    // SAFETY: the value is an NSString, which user defaults can hold.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&value), &NSString::from_str(APPEARANCE));
    }
}

/// The saved Home layout; the feed's own when none is saved or it does not decode.
pub fn home_layout() -> HomeLayout {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(HOME_LAYOUT))
        .map_or_else(HomeLayout::default, |v| HomeLayout::decode(&v.to_string()))
}

pub fn save_home_layout(layout: &HomeLayout) {
    let value = NSString::from_str(&layout.encode());
    // SAFETY: the value is an NSString, which user defaults can hold.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&value), &NSString::from_str(HOME_LAYOUT));
    }
}
