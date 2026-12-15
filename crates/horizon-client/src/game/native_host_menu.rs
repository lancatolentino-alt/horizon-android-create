//! A native mod's item menu on the host's own screen.
//!
//! `native_open_item_menu` and its helpers (`native_menus.rs`) serve the
//! players who are guests of the host's hub. The player at this keyboard (single
//! player, or the host of a LAN world) is not one, so an item's menu (the
//! Create filter, attribute filter and linked controller) had no way to open
//! for them. This opens the same menu on the host's own inventory screen: a
//! stand-in container (a key no block has) shows the mod's screen over the
//! player's inventory, a click on a ghost slot copies the cursor's item into
//! it (or clears it), and each click reaches the mod as `native_menu_clicked`,
//! as a guest's does. The mod calls the same functions for either player.
use super::{Game, Screen, native_server::NativeServerPlayer};
use std::sync::Mutex;
use horizon_client::{
    containers::{BlockEntity, ModBlockEntity},
    items::ItemStack,
    text::Text,
};

/// The key of the stand-in container: no world has a block there.
const HOST_MENU_KEY: (i32, i32, i32) = (i32::MIN, 0, 0);

/// A menu the mod asked for while the player's action ran as a guest's (the screen and container the
/// action sets are swapped back when it ends, so a menu opened then never stays): it opens at the
/// next tick (`host_menu_pump`).
#[allow(dead_code)]
struct PendingMenu {
    uuid: u128,
    menu: String,
    title: Text,
    items: Vec<Option<ItemStack>>,
    ghosts: Vec<usize>,
    free: Vec<usize>,
    data: Vec<i32>,
}

static PENDING: Mutex<Option<PendingMenu>> = Mutex::new(None);

/// The item menu open on the host's screen.
pub(super) struct HostItemMenu {
    uuid: u128,
    window: i32,
    /// Slots a click copies the cursor's item into, or clears.
    ghosts: Vec<usize>,
    /// Slots that hold real items.
    free: Vec<usize>,
}

impl Game<'_> {
    /// The UUID of the player at this keyboard, as the LAN host names them.
    pub(super) fn native_host_uuid(&self) -> u128 {
        if let Some(host) = &self.lan {
            return host.host_uuid;
        }
        match self.level.player_uuid {
            Some(u) => {
                u128::from(u[0] as u32) << 96
                    | u128::from(u[1] as u32) << 64
                    | u128::from(u[2] as u32) << 32
                    | u128::from(u[3] as u32)
            }
            None => horizon_protocol::crypto::offline_uuid(&self.options.player_name()),
        }
    }
    /// The player at this keyboard, while their own action runs (no guest's
    /// state is swapped in): where `native_acting_player` is None for them.
    pub(super) fn native_host_player(&self) -> Option<NativeServerPlayer> {
        if self.lan_acting.is_some() {
            return None;
        }
        let p = self.player.as_ref()?;
        Some(NativeServerPlayer {
            uuid: self.native_host_uuid(),
            name: self.options.player_name(),
            permission: 4,
            dimension: self.dim.id().to_owned(),
            position: [p.position.x, p.position.y, p.position.z],
            game_mode: self.mode_id(),
            health: p.health.health(),
            yaw: p.yaw,
            pitch: p.pitch,
        })
    }
    /// Whether `uuid` is the player at this keyboard: any player in single
    /// player (there is no hub), the host's own in a LAN world.
    pub(super) fn native_is_host_player(&self, uuid: u128) -> bool {
        self.lan.is_none() || uuid == self.native_host_uuid()
    }
    /// `native_open_item_menu` for the host's own player: its window id, or
    /// None for a menu type the game does not have or one with no screen.
    pub(super) fn host_open_item_menu(
        &mut self,
        uuid: u128,
        menu: &str,
        title: Text,
        items: Vec<Option<ItemStack>>,
        ghosts: Vec<usize>,
        free: Vec<usize>,
    ) -> Option<i32> {
        if self.lan_acting.is_some() {
            // Inside the player's action: opened once it is over.
            horizon_client::containers::mod_menu_type(menu)?;
            log::info!("create: host item menu {menu} asked inside an action: opens next tick");
            if let Ok(mut p) = PENDING.lock() {
                *p = Some(PendingMenu {
                    uuid,
                    menu: menu.to_owned(),
                    title,
                    items,
                    ghosts,
                    free,
                    data: Vec::new(),
                });
            }
            return Some(1);
        }
        self.host_open_item_menu_now(uuid, menu, items, ghosts, free)
    }
    /// Whether the host's item menu is the screen showing now.
    pub(super) fn host_menu_shown(&self) -> bool {
        self.host_menu.is_some()
            && self.screen == Screen::Inventory
            && self.container == Some(HOST_MENU_KEY)
    }
    /// Opens the menu a mod asked for inside an action, now that the action is over.
    pub(super) fn host_menu_pump(&mut self) {
        if self.lan_acting.is_some() {
            return;
        }
        if self.host_menu.is_some() && !self.host_menu_shown() {
            // another screen took over without closing it: the mod is told, the free slots given back
            self.host_item_menu_closed();
        }
        let Some(p) = PENDING.lock().ok().and_then(|mut p| p.take()) else {
            return;
        };
        let opened = self.host_open_item_menu_now(p.uuid, &p.menu, p.items, p.ghosts, p.free);
        log::info!("create: host item menu {} opened late: {opened:?}", p.menu);
        if opened.is_some() && !p.data.is_empty() {
            self.host_set_menu_data(p.uuid, p.data);
        }
    }
    fn host_open_item_menu_now(
        &mut self,
        uuid: u128,
        menu: &str,
        mut items: Vec<Option<ItemStack>>,
        ghosts: Vec<usize>,
        free: Vec<usize>,
    ) -> Option<i32> {
        log::info!("create: host_open_item_menu({menu}) for {uuid:032x}");
        let Some(mod_type) = horizon_client::containers::mod_menu_type(menu) else {
            log::warn!("create: host_open_item_menu: no mod menu type named {menu}");
            return None;
        };
        // In place of the menu that was open (and the cursor goes back).
        if self.container.is_some() || self.host_menu.is_some() {
            self.close_container();
        }
        items.resize(mod_type.slots, None);
        let key = HOST_MENU_KEY;
        self.world.block_entities.insert(
            key,
            BlockEntity::Mod(Box::new(ModBlockEntity {
                items,
                data: vec![0; mod_type.data_slots],
                ..Default::default()
            })),
        );
        let window = 1;
        self.container = Some(key);
        self.screen = Screen::Inventory;
        self.capture(false);
        self.right = false;
        self.open_native_screen(key, None, window, menu);
        if !self.native_screen_shown() {
            // The mod has no screen for it: the window closes again.
            log::warn!(
                "create: host_open_item_menu: no mod screen for {menu} (native_screen gave none)"
            );
            self.world.block_entities.remove(&key);
            self.container = None;
            self.screen = Screen::Playing;
            self.capture(true);
            return None;
        }
        log::info!("create: host item menu {menu} opened (window {window})");
        self.host_menu = Some(HostItemMenu {
            uuid,
            window,
            ghosts,
            free,
        });
        Some(window)
    }
    /// The container slots of the host's open item menu.
    pub(super) fn host_menu_items(&self, uuid: u128) -> Option<Vec<Option<ItemStack>>> {
        if let Ok(p) = PENDING.lock()
            && let Some(p) = p.as_ref().filter(|p| p.uuid == uuid)
        {
            return Some(p.items.clone());
        }
        self.host_menu.as_ref().filter(|m| m.uuid == uuid)?;
        match self.world.block_entities.get(&HOST_MENU_KEY)? {
            BlockEntity::Mod(m) => Some(m.items.clone()),
            _ => None,
        }
    }
    /// Replaces what the host's open item menu shows.
    pub(super) fn host_set_menu_items(
        &mut self,
        uuid: u128,
        mut items: Vec<Option<ItemStack>>,
    ) -> bool {
        if let Ok(mut p) = PENDING.lock()
            && let Some(p) = p.as_mut().filter(|p| p.uuid == uuid)
        {
            p.items = items;
            return true;
        }
        if !self.host_menu.as_ref().is_some_and(|m| m.uuid == uuid) {
            return false;
        }
        if let Some(BlockEntity::Mod(m)) = self.world.block_entities.get_mut(&HOST_MENU_KEY) {
            items.resize(m.items.len(), None);
            m.items = items;
        }
        true
    }
    /// Sets the data slots of the host's open item menu.
    pub(super) fn host_set_menu_data(&mut self, uuid: u128, data: Vec<i32>) -> bool {
        if let Ok(mut p) = PENDING.lock()
            && let Some(p) = p.as_mut().filter(|p| p.uuid == uuid)
        {
            p.data = data;
            return true;
        }
        let Some(window) = self
            .host_menu
            .as_ref()
            .filter(|m| m.uuid == uuid)
            .map(|m| m.window)
        else {
            return false;
        };
        for (i, v) in data.iter().enumerate() {
            self.native_screen_data(window, i as i16, *v as i16);
        }
        if let Some(BlockEntity::Mod(m)) = self.world.block_entities.get_mut(&HOST_MENU_KEY) {
            m.data = data;
        }
        true
    }
    /// Closes the host's item menu from the mod (`native_close_menu`): the
    /// screen closes as Escape would, and the mod hears `native_menu_closed`.
    pub(super) fn host_close_menu(&mut self, uuid: u128) -> bool {
        if let Ok(mut p) = PENDING.lock()
            && p.as_ref().is_some_and(|p| p.uuid == uuid)
        {
            *p = None;
            return true;
        }
        if !self.host_menu.as_ref().is_some_and(|m| m.uuid == uuid) {
            return false;
        }
        self.close_container();
        self.screen = Screen::Playing;
        self.capture(true);
        true
    }
    /// The inventory screen closes (`close_container`): an open item menu
    /// goes, its free slots' items back to the player, and the mod is told.
    pub(super) fn host_item_menu_closed(&mut self) {
        let Some(m) = self.host_menu.take() else {
            return;
        };
        log::info!("create: host item menu closed");
        let held: Vec<ItemStack> = match self.world.block_entities.get_mut(&HOST_MENU_KEY) {
            Some(BlockEntity::Mod(b)) => m
                .free
                .iter()
                .filter_map(|&i| b.items.get_mut(i).and_then(Option::take))
                .collect(),
            _ => Vec::new(),
        };
        for stack in held {
            self.give_or_drop(stack);
        }
        self.world.block_entities.remove(&HOST_MENU_KEY);
        if self.container == Some(HOST_MENU_KEY) {
            self.container = None;
        }
        self.mod_screen = None;
        self.native_menu_closed(m.uuid, m.window);
    }
    /// A click on a slot of the screen while the host's item menu is open:
    /// true when the menu took it. A ghost slot copies the cursor's item (one)
    /// into it, or is cleared by an empty cursor or a right click, and the mod
    /// hears it as `native_menu_clicked`; a slot of the menu that is neither
    /// ghost nor free does nothing; shift-click moves nothing.
    pub(super) fn host_item_menu_click(&mut self, slot: usize, right: bool, shift: bool) -> bool {
        let Some(m) = self.host_menu.as_ref() else {
            return false;
        };
        log::info!("create: host menu click: slot {slot} right {right} shift {shift}");
        if shift {
            return true;
        }
        if slot < 300 {
            return false;
        }
        let i = slot - 300;
        if m.free.contains(&i) {
            return false;
        }
        if !m.ghosts.contains(&i) {
            return true;
        }
        let (uuid, window) = (m.uuid, m.window);
        let put = if right {
            None
        } else {
            self.carried.clone().map(|mut c| {
                c.count = 1;
                c
            })
        };
        if let Some(BlockEntity::Mod(b)) = self.world.block_entities.get_mut(&HOST_MENU_KEY)
            && let Some(cell) = b.items.get_mut(i)
        {
            *cell = put;
        }
        self.native_menu_clicked(uuid, window, i as i32, i32::from(right), 0);
        true
    }
    /// A press on the mod screen's own button while the host's item menu is
    /// open: the mod hears it as a menu button (`mode` -1, as a guest's is).
    pub(super) fn host_item_menu_button(&mut self, button: i32) -> bool {
        let Some((uuid, window)) = self.host_menu.as_ref().map(|m| (m.uuid, m.window)) else {
            return false;
        };
        log::info!("create: host menu button {button}");
        self.native_menu_clicked(uuid, window, 0, button, -1);
        true
    }
}
