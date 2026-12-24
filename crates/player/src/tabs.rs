//! The tabs of the window: each keeps its own page, the pages before it and its search text.
//! They last as long as the program runs.

use crate::app::Page;

/// Most tabs open at once.
pub const MAX_TABS: usize = 12;

/// What a tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub page: Page,
    /// The pages the back button returns to, the latest last.
    pub history: Vec<Page>,
    pub search: String,
}

impl View {
    pub fn new(page: Page) -> Self {
        Self {
            page,
            history: Vec::new(),
            search: String::new(),
        }
    }
}

#[derive(Debug)]
struct Tab {
    /// Never used again, so that nothing kept under it (how far a page was scrolled) turns up
    /// in another tab.
    id: u64,
    /// `None` for the tab on screen: the player itself holds what that one shows.
    parked: Option<View>,
}

/// The open tabs, one of them on screen.
#[derive(Debug)]
pub struct Tabs {
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            tabs: vec![Tab {
                id: 0,
                parked: None,
            }],
            active: 0,
            next_id: 1,
        }
    }
}

impl Tabs {
    pub fn count(&self) -> usize {
        self.tabs.len()
    }

    /// The place of the tab on screen.
    pub fn active(&self) -> usize {
        self.active
    }

    /// The number of the tab on screen, which no other tab ever has.
    pub fn active_id(&self) -> u64 {
        self.tabs.get(self.active).map_or(0, |tab| tab.id)
    }

    pub fn can_open(&self) -> bool {
        self.tabs.len() < MAX_TABS
    }

    /// The page of every tab in order; `shown` is the one on screen.
    pub fn pages<'a>(&'a self, shown: &'a Page) -> impl Iterator<Item = &'a Page> {
        self.tabs
            .iter()
            .map(move |tab| tab.parked.as_ref().map_or(shown, |view| &view.page))
    }

    /// Brings the tab at `index` on screen: `shown` (what the screen shows now) is replaced by
    /// what that tab shows. Returns whether anything changed.
    pub fn select(&mut self, index: usize, shown: &mut View) -> bool {
        let Some(view) = self.tabs.get_mut(index).and_then(|tab| tab.parked.take()) else {
            return false;
        };
        let left = std::mem::replace(shown, view);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.parked = Some(left);
        }
        self.active = index;
        true
    }

    /// Opens a tab with `page` after the one on screen, and brings it on screen when `show`.
    /// Returns whether there was room.
    pub fn open(&mut self, page: Page, show: bool, shown: &mut View) -> bool {
        if !self.can_open() {
            return false;
        }
        let index = self.active + 1;
        let tab = Tab {
            id: self.next_id,
            parked: Some(View::new(page)),
        };
        self.next_id += 1;
        self.tabs.insert(index, tab);
        if show {
            self.select(index, shown);
        }
        true
    }

    /// Closes the tab at `index`; the last one stays. When it is the one on screen, the tab
    /// after it (or before it, at the end) takes its place.
    pub fn close(&mut self, index: usize, shown: &mut View) {
        if self.tabs.len() < 2 || index >= self.tabs.len() {
            return;
        }
        if index == self.active {
            let next = if index + 1 < self.tabs.len() {
                index + 1
            } else {
                index - 1
            };
            self.select(next, shown);
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
    }

    /// The place of the tab `steps` after the one on screen, around the ends.
    pub fn neighbour(&self, steps: isize) -> usize {
        let count = self.tabs.len() as isize;
        (self.active as isize + steps).rem_euclid(count) as usize
    }

    /// Changes what every tab that is not on screen shows.
    pub fn for_each_parked(&mut self, mut change: impl FnMut(&mut View)) {
        for view in self.tabs.iter_mut().filter_map(|tab| tab.parked.as_mut()) {
            change(view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(tabs: &Tabs, shown: &View) -> Vec<Page> {
        tabs.pages(&shown.page).cloned().collect()
    }

    #[test]
    fn each_tab_keeps_its_page_its_history_and_its_search() {
        let mut tabs = Tabs::default();
        let mut shown = View::new(Page::Home);
        assert_eq!((tabs.count(), tabs.active()), (1, 0));

        shown.history.push(Page::Home);
        shown.page = Page::Albums;
        shown.search = "night".to_owned();
        let first = shown.clone();
        assert!(tabs.open(Page::Tracks, true, &mut shown));
        assert_eq!(shown, View::new(Page::Tracks));
        assert_eq!(pages(&tabs, &shown), [Page::Albums, Page::Tracks]);
        assert_eq!(tabs.active(), 1);

        assert!(tabs.select(0, &mut shown));
        assert_eq!(shown, first);
        assert!(!tabs.select(0, &mut shown), "already on screen");
        assert!(!tabs.select(7, &mut shown), "no such tab");
        assert_eq!(shown, first);
        assert_eq!(pages(&tabs, &shown), [Page::Albums, Page::Tracks]);
    }

    #[test]
    fn a_tab_opened_behind_leaves_the_screen_alone() {
        let mut tabs = Tabs::default();
        let mut shown = View::new(Page::Home);
        assert!(tabs.open(Page::Artists, false, &mut shown));
        assert!(tabs.open(Page::Albums, false, &mut shown));
        assert_eq!(shown.page, Page::Home);
        assert_eq!(tabs.active(), 0);
        assert_eq!(
            pages(&tabs, &shown),
            [Page::Home, Page::Albums, Page::Artists]
        );
    }

    #[test]
    fn closing_keeps_the_right_tab_on_screen() {
        let mut tabs = Tabs::default();
        let mut shown = View::new(Page::Home);
        tabs.close(0, &mut shown);
        assert_eq!(tabs.count(), 1, "the last tab stays");
        tabs.open(Page::Albums, true, &mut shown);
        tabs.open(Page::Artists, true, &mut shown);
        tabs.open(Page::Tracks, true, &mut shown);
        // One before the one on screen: the screen stays.
        tabs.close(0, &mut shown);
        assert_eq!((shown.page.clone(), tabs.active()), (Page::Tracks, 2));
        // The last one, on screen: the one before it.
        tabs.close(2, &mut shown);
        assert_eq!((shown.page.clone(), tabs.active()), (Page::Artists, 1));
        // The first one, on screen: the one after it.
        tabs.select(0, &mut shown);
        tabs.close(0, &mut shown);
        assert_eq!((shown.page.clone(), tabs.active()), (Page::Artists, 0));
        assert_eq!(pages(&tabs, &shown), [Page::Artists]);
        tabs.close(5, &mut shown);
        assert_eq!(tabs.count(), 1);
    }

    #[test]
    fn numbers_are_never_used_twice_and_there_is_a_limit() {
        let mut tabs = Tabs::default();
        let mut shown = View::new(Page::Home);
        let mut seen = vec![tabs.active_id()];
        for _ in 0..5 {
            tabs.open(Page::Home, true, &mut shown);
            assert!(!seen.contains(&tabs.active_id()));
            seen.push(tabs.active_id());
            tabs.close(tabs.active(), &mut shown);
        }
        while tabs.can_open() {
            tabs.open(Page::Home, true, &mut shown);
        }
        assert_eq!(tabs.count(), MAX_TABS);
        assert!(!tabs.open(Page::Home, true, &mut shown));
        assert_eq!(tabs.active(), MAX_TABS - 1);
        assert_eq!(tabs.neighbour(1), 0);
        assert_eq!(tabs.neighbour(-1), MAX_TABS - 2);
    }

    #[test]
    fn the_tabs_behind_can_be_changed() {
        let mut tabs = Tabs::default();
        let mut shown = View::new(Page::Home);
        tabs.open(Page::Album("gone".to_owned()), false, &mut shown);
        tabs.for_each_parked(|view| view.page = Page::Albums);
        assert_eq!(pages(&tabs, &shown), [Page::Home, Page::Albums]);
    }
}
