//! Explicit directional navigation for a remote control.
//!
//! egui walks the focusable widgets with the arrow keys itself, and it picks
//! the next widget by *geometry*: the candidates are scored by the distance
//! between their axis ranges and the focused widget's, the ones outside a 45
//! degree cone are dropped, and a tie is broken by `id.hash()`. On a desktop
//! with a Tab key that is fine. On a television remote - four arrows, OK and
//! Back, no Tab - it is not: a row of tabs over a column of full width fields
//! puts the field the viewer wants outside the cone (its offset is mostly
//! sideways), two fields under one wide box score identically and the hash
//! order picks between them, and a press can walk the focus out of a window
//! that has no way back in.
//!
//! The compensation for that used to live in the call sites, one special case
//! per window: a tab strip locked by hand, an Up/Down seam answered after the
//! walk had already run, a focus put back on the next frame because the walk
//! had overruled it. Every one of them was a reaction to a decision egui had
//! already made, so none of them could be trusted, and adding a control meant
//! working out the new geometry all over again.
//!
//! This module takes the decision away from egui instead. A widget registered
//! here is navigated by *declaration*: it belongs to a scope, the scope has an
//! axis, and the axis gives the order. There is no geometry inside a scope and
//! therefore nothing to get wrong - Up and Down walk the members of a column,
//! Left and Right the members of a row, in the order they were drawn. Only the
//! crossing between scopes is answered by a flag on the scope itself (a handful
//! of edges for the whole application), and the wall keeps the geometric walk
//! it already had, because a uniform grid of tiles is exactly the shape the
//! walk is good at.
//!
//! egui is kept off the arrows at the end of each frame, with the same
//! [`egui::Memory::set_focus_lock_filter`] the tab strip used: the walk reads
//! it at the start of the *next* frame, when it decides whether a press is
//! offered to it at all. Between that and the arrows being taken out of the
//! input queue in `handle_keys`, the walk never moves the focus of a widget
//! registered here.
//!
//! Only the widgets of a window that opts in are registered, so the layer can
//! be turned on one window at a time.

use std::collections::HashMap;

use egui::{Context, EventFilter, Id, Rect, Response};

/// How far [`Nav::enter`] follows exits through scopes that drew nothing.
const MAX_EXITS: usize = 8;

/// How the members of a scope are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Members are side by side: Left / Right walk them, Up / Down leave.
    Row,
    /// Members are stacked: Up / Down walk them, Left / Right leave.
    Column,
}

/// One of the four arrows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    fn index(self) -> usize {
        match self {
            Dir::Up => 0,
            Dir::Down => 1,
            Dir::Left => 2,
            Dir::Right => 3,
        }
    }
}

/// Where a direction press goes once it walks off the end of a scope.
///
/// A scope that drew no members at all is passed through along its own exit in
/// the same direction rather than swallowing the press; see [`Nav::enter`].
#[derive(Debug, Clone, Copy)]
pub enum Exit {
    /// Into another scope: its entry control, or its first member.
    Scope(&'static str),
    /// Into another scope, at the member in the same seat as the one being
    /// left - the third member for the third, and so on.
    ///
    /// This is what a grid of equal rows wants: the layout picker is three rows
    /// of three, and Down from the middle of one row has to land on the middle
    /// of the next, not back at its left edge. A target with fewer members than
    /// the seat falls back to its last one.
    ScopeAt(&'static str),
}

/// A scope: its axis, the four ways out of it, whether its members are drawn
/// inside a scroll area, and whether a walk along its axis turns at the end.
#[derive(Debug, Clone, Copy)]
pub struct ScopeDef {
    axis: Axis,
    exits: [Option<Exit>; 4],
    scrolling: bool,
    wrap: bool,
}

impl ScopeDef {
    pub fn new(axis: Axis) -> Self {
        Self { axis, exits: [None; 4], scrolling: false, wrap: false }
    }

    pub fn exit(mut self, dir: Dir, exit: Exit) -> Self {
        self.exits[dir.index()] = Some(exit);
        self
    }

    /// Turns the walk at the ends of the axis instead of stopping there.
    ///
    /// A row of controls that is the whole world - there is nothing beyond
    /// either end - is a ring rather than a line: a remote that walks off the
    /// right wants the leftmost control back, and the other way round. Only
    /// the axis arrows turn; the cross-axis arrows still leave the scope by
    /// their exits. The caller opts in - a scope whose arrow already has an
    /// exit along the axis should not be wrapped, since the turn takes over
    /// that direction. No current scope asks for both.
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    /// Marks this scope's members as living inside a scroll area.
    ///
    /// egui's scroll areas do not follow the focus by themselves, so a body
    /// taller than its window would be walked blind; a member of a scrolling
    /// scope is scrolled into view when the arrows move the focus onto it. See
    /// [`Nav::reveal`] for why this is declared rather than assumed.
    pub fn scrolling(mut self) -> Self {
        self.scrolling = true;
        self
    }
}

/// What kind of control a registered widget is, which decides the arrows it
/// keeps for itself rather than giving to the focus.
///
/// A slider is moved with Left and Right and a [`egui::DragValue`] with Up and
/// Down; the other axis is the one that moves the focus. A text field keeps
/// Left and Right for its caret, which a form - a column - never needs for the
/// walk. A cycling button keeps Left and Right for stepping through its
/// choices, and lets Up and Down walk the form. A plain control keeps neither,
/// and all four arrows walk the scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Plain,
    Slider,
    DragValue,
    /// A text field: Left and Right move its caret, Up and Down walk the form.
    Text,
    /// A control that a sideways press steps to its next choice - the language
    /// picker. Up and Down are the focus's. The press is carried on the layer
    /// like a drag value's: see [`Nav::value_step`].
    Cycle,
}

/// Where a registered control lives.
#[derive(Debug, Clone, Copy)]
struct Slot {
    scope: &'static str,
    pos: usize,
    kind: Kind,
}

/// The navigation layer.
///
/// One frame is: [`begin`](Self::begin) at the top, [`step`](Self::step) when
/// the arrows are handed out, [`open`](Self::open) / [`item`](Self::item) while
/// the widgets are drawn, and [`finish`](Self::finish) at the end. Direction
/// presses are answered from the previous frame's layout, which is all egui
/// itself has to work with.
#[derive(Debug)]
pub struct Nav {
    defs: HashMap<&'static str, ScopeDef>,
    entries: HashMap<&'static str, Id>,
    prev: HashMap<Id, Slot>,
    prev_scopes: HashMap<&'static str, Vec<Id>>,
    cur: HashMap<Id, Slot>,
    cur_scopes: HashMap<&'static str, Vec<Id>>,
    open: Vec<&'static str>,
    value_step: i32,
    /// The control the arrows moved the focus to this frame, to be scrolled
    /// into view as it is drawn. Cleared at the start of every frame.
    revealed: Option<Id>,
    /// Controls drawn grey this frame. They are not stops in the walk, but a
    /// ring that was on one when it greyed needs somewhere to go.
    grey: Vec<Id>,
}

impl Nav {
    pub fn new(defs: &[(&'static str, ScopeDef)]) -> Self {
        Self {
            defs: defs.iter().copied().collect(),
            entries: HashMap::new(),
            prev: HashMap::new(),
            prev_scopes: HashMap::new(),
            cur: HashMap::new(),
            cur_scopes: HashMap::new(),
            open: Vec::new(),
            value_step: 0,
            revealed: None,
            grey: Vec::new(),
        }
    }

    /// Starts a frame: the layout collected now becomes the previous one.
    pub fn begin(&mut self) {
        self.cur.clear();
        self.cur_scopes.clear();
        self.open.clear();
        self.value_step = 0;
        self.revealed = None;
        self.grey.clear();
    }

    /// Opens a scope for the widgets drawn until the matching [`close`](Self::close).
    pub fn open(&mut self, scope: &'static str) {
        self.open.push(scope);
    }

    /// Closes the innermost scope.
    pub fn close(&mut self) {
        self.open.pop();
    }

    /// Sets the control a scope is entered at, overriding its first member.
    ///
    /// The tab strip uses this for the tab that is on, so that an Up out of the
    /// body comes back to the tab in use rather than to the leftmost one.
    pub fn set_entry(&mut self, scope: &'static str, id: Id) {
        self.entries.insert(scope, id);
    }

    /// Registers a plain control with the innermost open scope, in draw order.
    ///
    /// A grey control is not a stop: egui takes the focus away from it as it
    /// draws, so a ring the arrows could reach would vanish on arrival. It is
    /// remembered only so [`grey_handoff`](Self::grey_handoff) can move a ring
    /// that was already on it when it greyed.
    pub fn item(&mut self, response: &Response) {
        if !self.register(response) {
            return;
        }
        self.push(response.id, Kind::Plain);
        self.reveal(response);
    }

    /// Registers a control that keeps an axis of arrows for itself - a slider
    /// or a drag value. See [`Kind`].
    pub fn item_kind(&mut self, kind: Kind, response: &Response) {
        if !self.register(response) {
            return;
        }
        self.push(response.id, kind);
        self.reveal(response);
    }

    fn register(&mut self, response: &Response) -> bool {
        if !response.enabled() {
            self.grey.push(response.id);
            return false;
        }
        true
    }

    /// Registers a plain control by [`Id`], in the order this is called.
    ///
    /// [`item`](Self::item) is the usual entry point - a control registering
    /// itself as it is drawn, in draw order. This one is for a scope that
    /// decides its order *after* its controls have been drawn: the toolbar
    /// sorts what it drew left to right before handing it over, because the
    /// group it lays out right to left would otherwise register, and be
    /// walked, backwards. Nothing is revealed - see [`reveal`](Self::reveal)
    /// for a scope that scrolls.
    pub fn item_id(&mut self, id: Id) {
        self.push(id, Kind::Plain);
    }

    /// How many controls the innermost open scope has registered so far.
    ///
    /// This is the seat a control that is drawn *later* but belongs *here* takes
    /// with [`item_at`](Self::item_at) - a fold, whose header comes before the
    /// body it hides but whose response only arrives after it.
    pub fn seat(&self) -> usize {
        self.open
            .last()
            .and_then(|scope| self.cur_scopes.get(scope))
            .map_or(0, Vec::len)
    }

    /// Registers a control in the seat it belongs in, rather than at the end.
    ///
    /// Everything the scope registered in the meantime - the body of a fold -
    /// keeps its order and moves up one place, so the walk reaches this control
    /// first. See [`seat`](Self::seat); the response, when there is one, goes to
    /// [`reveal`](Self::reveal) separately.
    pub fn item_at(&mut self, seat: usize, id: Id) {
        self.push(id, Kind::Plain);
        let Some(&scope) = self.open.last() else {
            return;
        };
        let Some(members) = self.cur_scopes.get_mut(scope) else {
            return;
        };
        let last = members.len().saturating_sub(1);
        if seat >= last {
            return;
        }
        let id = members.remove(last);
        members.insert(seat, id);
        // The members that moved have to say so: the walk reads their positions.
        for (pos, member) in members.iter().enumerate() {
            if let Some(slot) = self.cur.get_mut(member) {
                slot.pos = pos;
            }
        }
    }

    fn push(&mut self, id: Id, kind: Kind) {
        let Some(&scope) = self.open.last() else {
            return;
        };
        let members = self.cur_scopes.entry(scope).or_default();
        let pos = members.len();
        members.push(id);
        self.cur.insert(id, Slot { scope, pos, kind });
    }

    /// Brings the control the arrows moved to into view, once.
    ///
    /// egui's scroll areas never follow the focus on their own, so a body taller
    /// than its window is walked blind without this. The request is made as the
    /// control is drawn, which is inside the scroll area that holds it - the
    /// only moment egui reads a scroll request from.
    ///
    /// It is made *only* for a member of a scope marked
    /// [`scrolling`](ScopeDef::scrolling), because egui's scroll request is a
    /// slot on the frame rather than on a scroll area: a control that is not in
    /// one and asked anyway would leave the request behind for the next scroll
    /// area in the same pass, and that one would scroll to the wrong place.
    ///
    /// [`item`](Self::item) calls this itself. It is public for a control whose
    /// response arrives after its registration - see [`item_id`](Self::item_id).
    pub fn reveal(&mut self, response: &Response) {
        if self.revealed == Some(response.id) {
            response.scroll_to_me(None);
            self.revealed = None;
        }
    }

    /// Arms [`reveal`](Self::reveal) for `id` on this frame.
    ///
    /// For a control that was given the focus after it had already been drawn -
    /// the next of a form, chosen at the end of the frame it was drawn in. A
    /// control outside a scrolling scope is ignored, for the reason given on
    /// [`reveal`](Self::reveal).
    pub fn arm_reveal(&mut self, id: Id) {
        if self.scrolling(id) {
            self.revealed = Some(id);
        }
    }

    /// Whether `id` was registered under a scope marked [`ScopeDef::scrolling`].
    fn scrolling(&self, id: Id) -> bool {
        self.prev
            .get(&id)
            .and_then(|slot| self.defs.get(slot.scope))
            .is_some_and(|def| def.scrolling)
    }

    /// [`item`](Self::item), handed the response and giving it back, so a call
    /// site reads `nav.tracked(ui.button("..."))` instead of a binding.
    pub fn tracked(&mut self, response: Response) -> Response {
        self.item(&response);
        response
    }

    /// [`item_kind`](Self::item_kind), handed the response and giving it back.
    pub fn tracked_kind(&mut self, kind: Kind, response: Response) -> Response {
        self.item_kind(kind, &response);
        response
    }

    /// Whether this layer owns `id` - that is, whether it was drawn under a
    /// scope last frame. Anything else is left to egui.
    pub fn owns(&self, id: Id) -> bool {
        self.prev.contains_key(&id)
    }

    /// Whether `id` was registered under a scope *this* frame.
    ///
    /// Read at the end of a frame, once everything has been drawn, to tell a
    /// control that is on screen from one that has just gone: egui keeps a
    /// focus it was asked for this frame even if the control was not drawn, and
    /// a focus with no widget is a panic in the accessibility tree.
    pub fn owns_now(&self, id: Id) -> bool {
        self.cur.contains_key(&id)
    }

    /// The kind `id` was registered with last frame, or [`Kind::Plain`].
    pub fn kind(&self, id: Id) -> Kind {
        self.prev.get(&id).map(|slot| slot.kind).unwrap_or_default()
    }

    /// The scope `id` belongs to, or `None` when this layer does not own it.
    ///
    /// The application asks this of the focused control when a direction press
    /// is spent: it has to know *which* body the press died in before it can
    /// move that body instead. See `XgViewApp::handle_keys`.
    pub fn scope_of(&self, id: Id) -> Option<&'static str> {
        self.prev.get(&id).map(|slot| slot.scope)
    }

    /// The control a scope is entered at on the last drawn frame, if any.
    ///
    /// A direction that walks off the picture into a bar needs somewhere to
    /// land, and the bar's first control is it - or the one `set_entry` named.
    /// The wall finds its bars through the ids their wrappers kept; a window,
    /// which has no such wrapper list, enters its row through this.
    pub fn first_in_scope(&self, scope: &'static str) -> Option<Id> {
        if let Some(&entry) = self.entries.get(scope) {
            return Some(entry);
        }
        self.prev_scopes.get(scope).and_then(|members| members.first().copied())
    }

    /// Records a sideways press on the value control that has the focus.
    ///
    /// A value control is adjusted with Left and Right, which the arrow walk
    /// cannot do for it; the layer carries the press here instead, and the
    /// control reads it back with [`value_step`](Self::value_step) as it is
    /// drawn. Cleared at the start of every frame.
    pub fn step_value(&mut self, delta: i32) {
        self.value_step += delta;
    }

    /// How many steps the focused value control should apply this frame.
    ///
    /// Negative is one step down, positive one step up; zero when neither
    /// sideways arrow was pressed.
    pub fn value_step(&self) -> i32 {
        self.value_step
    }

    /// The control a direction press from `focused` moves to.
    ///
    /// `None` means the press is spent: the end of a scope with no exit, or a
    /// focus this layer does not know. What comes back is remembered, and
    /// scrolled into view as it is drawn - see [`reveal`](Self::reveal).
    pub fn step(&mut self, focused: Id, dir: Dir) -> Option<Id> {
        let slot = self.prev.get(&focused)?;
        let def = *self.defs.get(slot.scope)?;
        let members = self.prev_scopes.get(slot.scope)?;

        let delta = match (def.axis, dir) {
            (Axis::Row, Dir::Left) => Some(-1isize),
            (Axis::Row, Dir::Right) => Some(1),
            (Axis::Column, Dir::Up) => Some(-1),
            (Axis::Column, Dir::Down) => Some(1),
            _ => None,
        };
        let mut target = None;
        if let Some(delta) = delta {
            let len = members.len();
            // A turning scope has no end along its axis: the one past the last
            // is the first, and the one before the first is the last. Only the
            // axis arrows get here, so the cross-axis exits below are untouched.
            let next = if def.wrap && len > 0 {
                Some((slot.pos as isize + delta).rem_euclid(len as isize) as usize)
            } else {
                let next = slot.pos as isize + delta;
                (next >= 0 && (next as usize) < len).then_some(next as usize)
            };
            target = next.map(|next| members[next]);
        }
        let target = match target {
            Some(target) => Some(target),
            None => self.enter(slot.scope, dir, slot.pos),
        };

        let revealed = target.filter(|target| self.scrolling(*target));
        self.revealed = revealed;
        target
    }

    /// Follows the exits of `scope` in one direction until a scope with a
    /// member is reached.
    ///
    /// An empty listing is the case this exists for. The file picker's
    /// shortcuts exit Down into the listing, and the listing exits Down into
    /// the save field; a folder with nothing in it registers no member in the
    /// listing's scope, and a plain `Exit::Scope` would then answer `None` -
    /// leaving the focus on the shortcuts with a name field and a Save button
    /// on screen that no key could reach. An empty scope is passed through
    /// instead, along that same direction's exit, until something is there.
    ///
    /// The walk is bounded: two scopes that point at each other would
    /// otherwise send a press round forever. Eight is more than any window in
    /// the viewer has scopes in a line.
    fn enter(&self, scope: &'static str, dir: Dir, seat: usize) -> Option<Id> {
        let mut scope = scope;
        for _ in 0..MAX_EXITS {
            let (key, at_seat) = match self.defs.get(scope)?.exits[dir.index()]? {
                Exit::Scope(key) => (key, false),
                Exit::ScopeAt(key) => (key, true),
            };
            if !at_seat {
                // An entry named by `set_entry` wins even when the scope it
                // lives in drew nothing this frame: the tab strip uses it to
                // return to the tab that is on.
                if let Some(&entry) = self.entries.get(key) {
                    return Some(entry);
                }
            }
            if let Some(members) = self.prev_scopes.get(key) {
                if !members.is_empty() {
                    return if at_seat {
                        // The same seat in the target, or its last member when
                        // the target is shorter than the seat.
                        members.get(seat).or_else(|| members.last()).copied()
                    } else {
                        members.first().copied()
                    };
                }
            }
            // Nothing was drawn in that scope on the last frame. Its own exit
            // in this direction is the next place to look.
            scope = key;
        }
        None
    }

    /// The control after `focused` in its own scope, or `None` at the end.
    ///
    /// This is where a value control that confirms with Enter hands the focus:
    /// to the next control of the form, rather than back to the tab strip. Read
    /// from the previous frame's layout, like [`step`](Self::step), and named
    /// as the layer knows it - a control that is not registered has no next.
    pub fn next_in_scope(&self, focused: Id) -> Option<Id> {
        let slot = self.prev.get(&focused)?;
        let members = self.prev_scopes.get(slot.scope)?;
        members.get(slot.pos + 1).copied()
    }

    /// Whether `id` was one of the controls greyed out as this frame was drawn.
    pub fn went_grey(&self, id: Id) -> bool {
        self.grey.contains(&id)
    }

    /// Where a ring on a control that has just greyed goes instead.
    ///
    /// The next live stop in the old scope is the natural answer; when the
    /// greyed control was last, the walk wraps rather than stranding the ring.
    /// The last frame's order is the one the viewer was walking, and this
    /// frame's `cur` says which of those stops are still live.
    pub fn grey_handoff(&self, id: Id) -> Option<Id> {
        if !self.went_grey(id) {
            return None;
        }
        let slot = self.prev.get(&id)?;
        let members = self.prev_scopes.get(slot.scope)?;
        if members.is_empty() {
            return None;
        }
        let next = members.iter().skip(slot.pos + 1).copied();
        let wrap = members.iter().take(slot.pos).copied();
        // A stop added while the old one greyed is still in this frame's
        // scope, even though the previous walk never saw it.
        let added = self
            .cur_scopes
            .get(slot.scope)
            .into_iter()
            .flatten()
            .copied()
            .filter(|candidate| !self.prev.contains_key(candidate));
        next.chain(added)
            .chain(wrap)
            .find(|candidate| self.cur.contains_key(candidate))
    }

    /// Keeps a hand-off target from being a control that greyed this frame.
    pub fn live(&self, id: Id) -> Option<Id> {
        if self.went_grey(id) {
            self.grey_handoff(id)
        } else {
            Some(id)
        }
    }

    /// The control a frame should put the focus back on when it has none.
    ///
    /// One answer for both surfaces: a control that greyed out hands on to its
    /// live neighbour, an Enter that confirmed a form hands on to the next
    /// control in its scope, and with neither the control that held the focus
    /// as the frame began - or the panel's anchor - takes it back. Returns the
    /// control, if there is one; the caller asks its own context for the focus.
    pub fn recover_focus(
        &self,
        ctx: &Context,
        focus_before: Option<Id>,
        file_dialog_open: bool,
        anchor: Option<Id>,
    ) -> Option<Id> {
        if ctx.memory(|memory| memory.focused()).is_some() {
            return None;
        }
        let grey_next = focus_before
            .filter(|before| self.went_grey(*before))
            .and_then(|before| self.grey_handoff(before));
        // The file picker keeps its own focus rules; only the panels and the
        // bars hand on from an Enter confirmation.
        let form_next = if file_dialog_open {
            None
        } else if ctx.input(|input| input.key_pressed(egui::Key::Enter)) {
            focus_before.and_then(|before| self.next_in_scope(before))
        } else {
            None
        };
        if let Some(next) = grey_next.or(form_next).and_then(|id| self.live(id)) {
            return Some(next);
        }
        if file_dialog_open {
            return None;
        }
        focus_before
            .and_then(|id| self.live(id))
            .filter(|id| self.owns_now(*id))
            .or_else(|| anchor.and_then(|id| self.live(id)))
    }

    /// Registers a bar's controls after they have been drawn, in visual
    /// order. A right-to-left group is laid out from the right end backwards,
    /// so drawing order is not the order the remote walks. The caller keeps
    /// the sorted list for its own geometry questions.
    pub fn register_row(&mut self, items: &mut Vec<(Id, Rect)>) {
        items.sort_by(|(_, left), (_, right)| left.center().x.total_cmp(&right.center().x));
        for (id, _) in &*items {
            self.item_id(*id);
        }
    }

    /// A control registered in a scope with no definition can be focused
    /// (`owns` only needs `prev`) but can never be walked out of: `step` looks
    /// the scope up and returns nothing. That is a silent dead key, and it is
    /// exactly how the custom-grid editor broke on a secondary window. Each
    /// surface calls this at the end of its frame, naming the scope if one was
    /// missed, rather than leaving a screen unresponsive with no clue.
    pub fn assert_scopes_defined(&self) {
        #[cfg(debug_assertions)]
        for (id, slot) in &self.cur {
            assert!(
                self.defs.contains_key(slot.scope),
                "nav scope {:?} on {:?} has no definition; add it to surface_scopes",
                slot.scope,
                id
            );
        }
    }

    /// Ends a frame: keeps egui's own walk off the arrows of whatever this
    /// layer has focused, and makes this frame's layout the previous one.
    pub fn finish(&mut self, ctx: &Context) {
        if let Some(focused) = ctx.memory(|memory| memory.focused()) {
            // A control greyed this frame is still in `prev`, but egui has
            // taken its focus away: keeping the arrows locked there would
            // leave a ring that answers nothing.
            let owned = self.cur.contains_key(&focused)
                || (self.prev.contains_key(&focused) && !self.went_grey(focused));
            if owned {
                ctx.memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        focused,
                        EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() },
                    );
                });
            }
        }
        self.prev = std::mem::take(&mut self.cur);
        self.prev_scopes = std::mem::take(&mut self.cur_scopes);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of the "Add devices" window: a row of tabs over a column.
    fn nav() -> Nav {
        Nav::new(&[
            ("tabs", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("body"))),
            ("body", ScopeDef::new(Axis::Column).exit(Dir::Up, Exit::Scope("tabs"))),
        ])
    }

    /// Draws one frame: `tabs` in the row, then `body` in the column.
    fn frame(nav: &mut Nav, tabs: &[Id], body: &[Id]) {
        let ctx = Context::default();
        nav.begin();
        nav.open("tabs");
        for id in tabs {
            nav.push(*id, Kind::Plain);
        }
        nav.close();
        nav.open("body");
        for id in body {
            nav.push(*id, Kind::Plain);
        }
        nav.close();
        nav.finish(&ctx);
    }

    #[test]
    fn a_scope_can_be_entered_at_its_first_control() {
        let (first, second) = (Id::new("first"), Id::new("second"));
        let mut nav = nav();
        frame(&mut nav, &[first, second], &[]);
        assert_eq!(nav.first_in_scope("tabs"), Some(first), "the first control drawn");

        // `set_entry` names where a scope is entered, overriding its first.
        nav.set_entry("tabs", second);
        assert_eq!(nav.first_in_scope("tabs"), Some(second));
        assert_eq!(nav.first_in_scope("body"), None, "a scope that drew nothing");
    }

    #[test]
    fn a_turning_row_wraps_at_both_ends() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let ctx = Context::default();
        // A bar with nothing beyond either edge: its own arrows turn rather
        // than spend the press at the end. The cross-axis exit is kept.
        let mut nav = Nav::new(&[(
            "bar",
            ScopeDef::new(Axis::Row).wrap().exit(Dir::Down, Exit::Scope("body")),
        )]);
        nav.begin();
        nav.open("bar");
        for id in [a, b, c] {
            nav.item_id(id);
        }
        nav.close();
        nav.open("body");
        nav.item_id(Id::new("below"));
        nav.close();
        nav.finish(&ctx);

        assert_eq!(nav.step(a, Dir::Right), Some(b));
        assert_eq!(nav.step(c, Dir::Right), Some(a), "past the right is the left again");
        assert_eq!(nav.step(a, Dir::Left), Some(c), "before the left is the right again");
        assert_eq!(nav.step(c, Dir::Left), Some(b));
        // Turning along the row leaves its cross-axis exit alone: Down still
        // leaves for the scope below, as it did before the row could turn.
        assert_eq!(nav.step(a, Dir::Down), Some(Id::new("below")));
        // A single control is a ring of one: it stays where it is.
        let mut one = Nav::new(&[("bar", ScopeDef::new(Axis::Row).wrap())]);
        one.begin();
        one.open("bar");
        one.item_id(a);
        one.close();
        one.finish(&ctx);
        assert_eq!(one.step(a, Dir::Right), Some(a));
        assert_eq!(one.step(a, Dir::Left), Some(a));
    }

    #[test]
    fn controls_are_invisible_to_the_ring_until_the_frame_is_finished() {
        // This is the bug a second viewport is prone to: the controls get
        // pushed into `cur`, but if the frame ends without `finish` the walk
        // reads `prev` for ever and sees nothing - a focus on the bar is then
        // read back as "the page has it", and the arrows go to the grid.
        let (first, second) = (Id::new("first"), Id::new("second"));
        let ctx = Context::default();
        let mut nav = nav();
        nav.begin();
        nav.open("tabs");
        nav.push(first, Kind::Plain);
        nav.push(second, Kind::Plain);
        nav.close();
        assert!(!nav.owns(first), "unfinished controls are not yet in the ring");
        assert_eq!(nav.first_in_scope("tabs"), None);

        nav.finish(&ctx);
        assert!(nav.owns(first), "finish publishes them for the next frame");
        assert_eq!(nav.first_in_scope("tabs"), Some(first));
        assert_eq!(nav.step(first, Dir::Right), Some(second));
    }

    #[test]
    fn a_row_walks_its_members_and_stops_at_the_ends() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let mut nav = nav();
        frame(&mut nav, &[a, b, c], &[]);

        assert_eq!(nav.step(a, Dir::Right), Some(b));
        assert_eq!(nav.step(b, Dir::Right), Some(c));
        assert_eq!(nav.step(b, Dir::Left), Some(a));
        assert_eq!(nav.step(a, Dir::Left), None, "nothing beside the strip");
        assert_eq!(nav.step(c, Dir::Right), None);
    }

    #[test]
    fn down_leaves_the_strip_for_the_first_control_of_the_body() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let (x, y) = (Id::new("x"), Id::new("y"));
        let mut nav = nav();
        frame(&mut nav, &[a, b, c], &[x, y]);

        assert_eq!(nav.step(b, Dir::Down), Some(x));
    }

    /// A grid of equal rows: `ScopeAt` lands on the same seat in the next row,
    /// which is what keeps a column under the viewer's finger.
    #[test]
    fn a_scope_at_exit_keeps_the_seat_across_rows() {
        let ids: Vec<Id> = (0..9).map(|slot| Id::new(("grid", slot))).collect();
        let mut nav = Nav::new(&[
            ("row-0", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::ScopeAt("row-1"))),
            ("row-1", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("row-0")).exit(Dir::Down, Exit::ScopeAt("row-2"))),
            ("row-2", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("row-1"))),
        ]);
        let ctx = Context::default();
        nav.begin();
        for (row, scope) in ["row-0", "row-1", "row-2"].iter().enumerate() {
            nav.open(scope);
            for id in &ids[row * 3..row * 3 + 3] {
                nav.push(*id, Kind::Plain);
            }
            nav.close();
        }
        nav.finish(&ctx);

        assert_eq!(nav.step(ids[0], Dir::Down), Some(ids[3]), "left column");
        assert_eq!(nav.step(ids[1], Dir::Down), Some(ids[4]), "middle column");
        assert_eq!(nav.step(ids[2], Dir::Down), Some(ids[5]), "right column");
        assert_eq!(nav.step(ids[5], Dir::Up), Some(ids[2]));
        assert_eq!(nav.step(ids[7], Dir::Down), None, "the last row has no exit");
    }

    /// A `ScopeAt` into a shorter row falls back to its last member rather than
    /// dropping the press.
    #[test]
    fn a_scope_at_exit_falls_back_to_the_last_member() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let (x, y) = (Id::new("x"), Id::new("y"));
        let mut nav = Nav::new(&[
            ("wide", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::ScopeAt("narrow"))),
            ("narrow", ScopeDef::new(Axis::Row)),
        ]);
        let ctx = Context::default();
        nav.begin();
        nav.open("wide");
        for id in [a, b, c] {
            nav.push(id, Kind::Plain);
        }
        nav.close();
        nav.open("narrow");
        for id in [x, y] {
            nav.push(id, Kind::Plain);
        }
        nav.close();
        nav.finish(&ctx);

        assert_eq!(nav.step(a, Dir::Down), Some(x), "the first seat exists");
        assert_eq!(nav.step(c, Dir::Down), Some(y), "the third seat falls back to the last");
    }

    #[test]
    fn a_column_walks_its_members_and_up_returns_to_the_tab_in_use() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let (x, y) = (Id::new("x"), Id::new("y"));
        let mut nav = nav();
        frame(&mut nav, &[a, b, c], &[x, y]);

        assert_eq!(nav.step(x, Dir::Down), Some(y));
        assert_eq!(nav.step(y, Dir::Up), Some(x));
        assert_eq!(nav.step(y, Dir::Down), None, "end of the column");
        assert_eq!(nav.step(x, Dir::Left), None, "the column has no sideways exit");
        // With no entry set, an Up out of the body falls back to the first tab.
        assert_eq!(nav.step(x, Dir::Up), Some(a));
    }

    /// A scope that drew nothing is walked *through*, not into. The file
    /// picker's listing in an empty folder is the case this exists for: the
    /// shortcuts exit Down into it, it exits Down into the save field, and
    /// without this the press died in the empty scope with a name field and a
    /// Save button on screen that no arrow could reach. Up has to unwind the
    /// same way.
    #[test]
    fn an_exit_walks_through_a_scope_that_drew_nothing() {
        let (place, field, save) =
            (Id::new("place"), Id::new("field"), Id::new("save"));
        let mut nav = Nav::new(&[
            ("places", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("list"))),
            ("list", ScopeDef::new(Axis::Column)
                .exit(Dir::Up, Exit::Scope("places"))
                .exit(Dir::Down, Exit::Scope("field"))),
            ("field", ScopeDef::new(Axis::Row)
                .exit(Dir::Up, Exit::Scope("list"))
                .exit(Dir::Down, Exit::Scope("button"))),
            ("button", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::Scope("field"))),
        ]);
        let ctx = Context::default();

        // A frame with an empty listing: it opens and closes but registers no
        // member, exactly as the picker draws a folder with no files.
        nav.begin();
        nav.open("places");
        nav.push(place, Kind::Plain);
        nav.close();
        nav.open("list");
        nav.close();
        nav.open("field");
        nav.push(field, Kind::Plain);
        nav.close();
        nav.open("button");
        nav.push(save, Kind::Plain);
        nav.close();
        nav.finish(&ctx);

        assert_eq!(nav.step(place, Dir::Down), Some(field), "the empty listing is skipped");
        assert_eq!(nav.step(field, Dir::Down), Some(save));
        assert_eq!(nav.step(save, Dir::Up), Some(field));
        assert_eq!(nav.step(field, Dir::Up), Some(place), "and Up skips it on the way back");
    }

    #[test]
    fn the_entry_sends_the_return_to_the_tab_in_use() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let x = Id::new("x");
        let mut nav = nav();
        frame(&mut nav, &[a, b, c], &[x]);
        nav.set_entry("tabs", c);

        assert_eq!(nav.step(x, Dir::Up), Some(c));
    }

    #[test]
    fn owns_only_the_controls_drawn_under_a_scope() {
        let a = Id::new("a");
        let mut nav = nav();
        frame(&mut nav, &[a], &[]);

        assert!(nav.owns(a));
        assert!(!nav.owns(Id::new("elsewhere")));
        assert_eq!(nav.scope_of(a), Some("tabs"), "the scope a control was drawn under");
        assert_eq!(nav.scope_of(Id::new("elsewhere")), None);
    }

    #[test]
    fn the_kind_is_kept_for_what_it_was_registered_as() {
        let (slider, plain) = (Id::new("slider"), Id::new("plain"));
        let mut nav = nav();
        let ctx = Context::default();
        nav.begin();
        nav.open("body");
        nav.push(slider, Kind::Slider);
        nav.push(plain, Kind::Plain);
        nav.close();
        nav.finish(&ctx);

        assert_eq!(nav.kind(slider), Kind::Slider);
        assert_eq!(nav.kind(plain), Kind::Plain);
        assert_eq!(nav.kind(Id::new("unknown")), Kind::Plain);
    }

    #[test]
    fn a_move_into_a_scrolling_scope_is_remembered_for_reveal() {
        let (a, x) = (Id::new("a"), Id::new("x"));
        let mut nav = Nav::new(&[
            ("tabs", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("body"))),
            ("body", ScopeDef::new(Axis::Column).scrolling().exit(Dir::Up, Exit::Scope("tabs"))),
        ]);
        frame(&mut nav, &[a], &[x]);

        // Down into the column: the control has to be brought into view.
        assert_eq!(nav.step(a, Dir::Down), Some(x));
        assert_eq!(nav.revealed, Some(x));

        // Back up to the row: nothing about a tab is off screen, and asking
        // would leave a scroll request for the body's scroll area to consume.
        assert_eq!(nav.step(x, Dir::Up), Some(a));
        assert_eq!(nav.revealed, None);
    }

    #[test]
    fn a_move_inside_a_scope_that_does_not_scroll_is_not_revealed() {
        let (a, b) = (Id::new("a"), Id::new("b"));
        let mut nav = nav();
        frame(&mut nav, &[a, b], &[]);

        assert_eq!(nav.step(a, Dir::Right), Some(b));
        assert_eq!(nav.revealed, None);
    }

    /// A value control that confirms with Enter hands the focus to the control
    /// after it in the same scope; the last one has nowhere to hand it.
    #[test]
    fn the_next_control_is_the_one_after_it_in_its_scope() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let mut nav = nav();
        frame(&mut nav, &[], &[a, b, c]);

        assert_eq!(nav.next_in_scope(a), Some(b));
        assert_eq!(nav.next_in_scope(b), Some(c));
        assert_eq!(nav.next_in_scope(c), None, "the last control has no next");
        assert_eq!(nav.next_in_scope(Id::new("elsewhere")), None);
    }

    /// A grey control is drawn, but it is not a stop: egui takes the focus
    /// away from it as it draws, so a ring the arrows reached there would
    /// simply vanish. The walk goes from the live control before it to the
    /// live one after it.
    #[test]
    fn a_grey_control_is_not_a_stop_in_the_walk() {
        let ctx = Context::default();
        let mut nav = Nav::new(&[("body", ScopeDef::new(Axis::Row))]);
        let mut ids = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 60.0))),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                nav.open("body");
                for (slot, enabled) in [true, false, true].into_iter().enumerate() {
                    let response = ui.add_enabled(enabled, egui::Button::new(format!("control {slot}")));
                    ids.push(response.id);
                    nav.tracked(response);
                }
                // A whole disabled UI gives every child the same grey flag.
                ui.add_enabled_ui(false, |ui| {
                    let response = ui.button("disabled ui");
                    ids.push(response.id);
                    nav.tracked(response);
                });
                nav.close();
            });
            nav.finish(ctx);
        });

        assert_eq!(ids.len(), 4);
        assert!(nav.owns(ids[0]), "the first button is live");
        assert!(!nav.owns(ids[1]), "the grey button must not be in the ring");
        assert!(!nav.owns(ids[3]), "a disabled UI's child must not be in the ring");
        assert!(nav.went_grey(ids[1]));
        assert!(nav.went_grey(ids[3]));
        assert_eq!(nav.step(ids[0], Dir::Right), Some(ids[2]));
    }

    /// A ring already on a control when it greys goes to the next live stop;
    /// the last one wraps instead of stranding the ring, and an all-grey scope
    /// has no hand-off to make.
    #[test]
    fn a_ring_on_a_greyed_control_moves_to_the_next_live_stop() {
        let (a, b, c) = (Id::new("a"), Id::new("b"), Id::new("c"));
        let ctx = Context::default();
        let mut nav = nav();
        frame(&mut nav, &[], &[a, b, c]);

        nav.begin();
        nav.grey.push(b);
        nav.open("body");
        nav.push(c, Kind::Plain);
        nav.close();
        // The hand-off is read in `end_frame`, before `finish` swaps the
        // previous and current layouts.
        assert_eq!(nav.grey_handoff(b), Some(c), "the next live stop takes the ring");
        assert_eq!(nav.live(c), Some(c));
        nav.finish(&ctx);

        frame(&mut nav, &[], &[a, b]);
        nav.begin();
        nav.grey.push(b);
        nav.open("body");
        nav.push(a, Kind::Plain);
        // `c` is drawn in place of the greyed `b` on this frame.
        nav.push(c, Kind::Plain);
        nav.close();
        assert_eq!(nav.grey_handoff(b), Some(c), "a control drawn in the grey one's place takes the ring");
        nav.finish(&ctx);

        frame(&mut nav, &[], &[a, b, c]);
        nav.begin();
        nav.grey.extend([a, b, c]);
        nav.open("body");
        nav.push(a, Kind::Plain);
        nav.push(b, Kind::Plain);
        nav.close();
        assert_eq!(nav.grey_handoff(c), Some(a), "the last stop wraps around");
        nav.finish(&ctx);

        frame(&mut nav, &[], &[a, b, c]);
        nav.begin();
        nav.grey.extend([a, b, c]);
        nav.open("body");
        nav.close();
        assert_eq!(nav.grey_handoff(a), None, "nowhere live to hand to");
        assert_eq!(nav.live(a), None);
        nav.finish(&ctx);
    }

    /// The reveal for the control the form handed the focus to is armed on the
    /// frame it is drawn in, and only for a member of a scrolling scope.
    #[test]
    fn arming_a_reveal_waits_for_a_control_that_scrolls() {
        let (a, x) = (Id::new("a"), Id::new("x"));
        let mut nav = Nav::new(&[
            ("tabs", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("body"))),
            ("body", ScopeDef::new(Axis::Column).scrolling().exit(Dir::Up, Exit::Scope("tabs"))),
        ]);
        frame(&mut nav, &[a], &[x]);

        nav.arm_reveal(x);
        assert_eq!(nav.revealed, Some(x));
        nav.arm_reveal(a);
        assert_eq!(nav.revealed, Some(x), "a tab is not in a scrolling scope");
    }

    /// A fold is drawn header first and hands back a response only after its
    /// body has been drawn as well, so its header is registered into a seat
    /// taken before it - which is what puts it ahead of what it hides.
    #[test]
    fn a_control_drawn_last_can_take_an_earlier_seat() {
        let (above, fold, inside) = (Id::new("above"), Id::new("fold"), Id::new("inside"));
        let mut nav = Nav::new(&[("body", ScopeDef::new(Axis::Column))]);
        let ctx = Context::default();

        nav.begin();
        nav.open("body");
        nav.push(above, Kind::Plain);
        let seat = nav.seat();
        nav.push(inside, Kind::Plain); // the fold's body, drawn before its header
        nav.item_at(seat, fold);
        nav.close();
        nav.finish(&ctx);

        assert_eq!(seat, 1, "the fold's seat is between the control above and its body");
        assert_eq!(nav.step(above, Dir::Down), Some(fold), "the fold walks before what it hides");
        assert_eq!(nav.step(fold, Dir::Down), Some(inside));
        assert_eq!(nav.step(inside, Dir::Up), Some(fold));
        assert_eq!(nav.step(fold, Dir::Up), Some(above));
    }

    /// The scroll `XgViewApp::settings_panel` asks a body for when the arrows
    /// have nowhere left to go has to move it *down*.
    ///
    /// The sign is the wheel's, not the obvious one: `Ui::scroll_with_delta`
    /// writes a value egui inverts again before it adds it to the offset, so a
    /// positive y scrolls up and is clamped away at the top of a body - a
    /// request that reports success and moves nothing.
    #[test]
    fn a_remote_scroll_of_a_body_moves_it() {
        let ctx = Context::default();
        let mut offset = 0.0f32;
        let mut content = 0.0f32;
        let mut view = 0.0f32;

        for frame in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(240.0, 120.0))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let out = egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if frame > 0 {
                                ui.scroll_with_delta(egui::vec2(0.0, -100.0));
                            }
                            for line in 0..20 {
                                ui.label(format!("line {line}"));
                            }
                        });
                    offset = out.state.offset.y;
                    content = out.content_size.y;
                    view = out.inner_rect.height();
                });
            });
        }

        assert!(content > view, "nothing to scroll: content {content}, view {view}");
        assert!(offset > 0.0, "the body did not move: offset {offset}");
    }

    #[test]
    fn the_control_the_arrows_move_to_is_scrolled_into_view() {
        const CONTROLS: usize = 10;

        let ctx = Context::default();
        let mut nav = Nav::new(&[("body", ScopeDef::new(Axis::Column).scrolling())]);
        let mut ids = Vec::new();
        let mut rects = Vec::new();
        let mut view = egui::Rect::NOTHING;
        let mut offset = 0.0f32;

        // One frame to draw the body and learn its controls, then one frame per
        // press: the window shows about two of the ten.
        for frame in 0..CONTROLS + 2 {
            nav.begin();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 60.0))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if frame > 0 {
                        // The arrows are handed out before the controls are
                        // drawn, the way `handle_keys` does it.
                        if frame == 1 {
                            ctx.memory_mut(|memory| memory.request_focus(ids[0]));
                        }
                        if let Some(from) = ctx.memory(|memory| memory.focused()) {
                            if let Some(to) = nav.step(from, Dir::Down) {
                                ctx.memory_mut(|memory| memory.request_focus(to));
                            }
                        }
                    }
                    let out = egui::ScrollArea::vertical().animated(false).show(ui, |ui| {
                        nav.open("body");
                        rects.clear();
                        for control in 0..CONTROLS {
                            let response = ui.add(egui::Button::new(format!("control {control}")));
                            if frame == 0 {
                                ids.push(response.id);
                            }
                            rects.push(response.rect);
                            nav.tracked(response);
                        }
                        nav.close();
                    });
                    view = out.inner_rect;
                    offset = out.state.offset.y;
                });
                // The end of the frame, as the application does it: this
                // frame's layout becomes the one the next arrows are answered
                // from.
                nav.finish(ctx);
            });
        }

        let focused = ctx.memory(|memory| memory.focused()).expect("a control has the focus");
        let index = ids.iter().position(|id| *id == focused).expect("a control of the body");
        assert!(index > 0, "the arrows walked nowhere");
        assert!(offset > 0.0, "the body never scrolled");
        assert!(
            view.contains(rects[index].center()),
            "the focused control is off screen: {index} at {:?}, view {view:?}",
            rects[index]
        );
    }
}