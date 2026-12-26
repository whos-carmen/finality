--!strict
-- Luau type definitions for Horizon's `finality-lua` scripting runtime.
-- Drop this file into your mod's workspace and point Luau LSP at it for autocomplete.

export type GoalFlag = "move" | "look" | "jump" | "target"

export type RaycastHit = {
    block: vector,
    position: vector,
    normal: vector,
    distance: number,
}

export type NearbyEntity = {
    id: number,
    social_id: string?,
    velocity: vector,
    kind: string,
    position: vector,
    distance: number,
    hostile: boolean,
}

export type PlayerInfo = {
    id: number,
    name: string,
    uuid: string,
    position: vector,
    x: number, -- the same position, in full precision
    y: number,
    z: number,
    yaw: number,
    pitch: number,
    dimension: string,
    game_mode: number,
    held: { item: string }?,
    effects: { string },
    armor: { string },
}

export type Mob = {
    id: number,
    kind: string,
    position: vector,
    yaw: number,
    pitch: number,
    baby: boolean,
    in_water: boolean,
    navigation_done: boolean,
    nearest_player: PlayerInfo?,
    -- One persistent table shared by this mob's goals and events. Change its fields.
    data: { [any]: any },
    block: (self: Mob, x: number, y: number, z: number) -> string?,
    surface_height: (self: Mob, x: number, z: number) -> number?,
    nearby: (self: Mob, range: number?) -> { NearbyEntity },
    nearest: (self: Mob, kind: string, range: number?) -> NearbyEntity?,
    -- raycast_blocks, has_line_of_sight and can_see share one budget of 32 rays per
    -- goal callback; a 33rd ray raises an error rather than returning false.
    raycast_blocks: (self: Mob, target: vector) -> RaycastHit?,
    has_line_of_sight: (self: Mob, target: vector) -> boolean,
    jump: (self: Mob) -> (),
    look_at: (self: Mob, target: vector) -> (),
    navigate_to: (self: Mob, target: vector, speed: number) -> boolean,
    move_to: (self: Mob, target: vector, speed: number) -> boolean,
    stop_navigation: (self: Mob) -> (),
    delta_movement: (self: Mob) -> vector,
    set_delta_movement: (self: Mob, velocity: vector) -> boolean,
    add_delta_movement: (self: Mob, delta: vector) -> boolean,
}

export type PositionPreferences = {
    min_cost: number?,
    direction: vector?,
    toward: vector?,
    away: vector?,
}

export type CoverCandidate = {
    position: vector,
    cost: number,
    distance: number,
    progress: number,
    cover: boolean,
    visible: boolean,
    unknown: boolean,
}

export type ReachableArea = {
    count: number,
    truncated: boolean,
    contains: (self: ReachableArea, position: vector) -> boolean,
    cost: (self: ReachableArea, position: vector) -> number?,
    positions: (self: ReachableArea) -> { vector },
    best: (self: ReachableArea, options: PositionPreferences?) -> vector?,
    choose_weighted: (self: ReachableArea, draw: number, options: PositionPreferences?) -> vector?,
    cover: (self: ReachableArea) -> { CoverCandidate }?,
}

export type ReachableAreaOptions = {
    cover_from: vector?,
    cover_limit: number?,
}

export type GroupNeighbors = {
    members: { NearbyEntity },
    count: number,
    center: vector?,
    velocity: vector?,
    spread: number?,
}

-- Optional bounded claim about a remembered subject. `subject` is where the
-- observer believes the water or danger is; the signal's own `position` stays
-- the caller's. Hops are capped at 3 and `observed` may be at most 600 ticks
-- old. A relay keeps `origin`, `incident`, `subject`, `observed` and cannot
-- exceed the origin's `confidence`; `hops` is 0 exactly when the sender is the
-- origin. Violations raise; a refused relay returns false from emit_signal.
export type SignalReportOptions = {
    subject: vector,
    observed: number, -- original observation tick (integer, <= horizon.game_time())
    incident: string, -- 1..96 bytes, unique per origin
    origin: string?, -- social_id of the first observer; omit when it is the sender
    confidence: number?, -- 0..1, default 1
    hops: number?, -- 0..3, default 0
}

export type SignalReport = {
    subject: vector,
    observed: number,
    age: number, -- game ticks since `observed`
    origin: string,
    incident: string,
    confidence: number,
    hops: number,
    relayed: boolean, -- hops > 0: a rumor, not the sender's own sighting
}

export type SignalOptions = {
    group: string?,
    radius: number?,
    duration: number?,
    strength: number?,
    report: SignalReportOptions?,
}

export type SocialSignal = {
    kind: string,
    source: string,
    position: vector,
    distance: number,
    strength: number,
    tick: number,
    report: SignalReport?,
}

export type HeardEvent = {
    kind: string,
    tick: number,
    position: vector,
    strength: number,
    muffled: boolean,
}

export type GoalMob = Mob & {
    -- Authoritative server pose at callback entry, not interpolated client
    -- rendering. Nil if the goal backend does not provide a pose.
    head_yaw: number?,
    head_pitch: number?,
    body_yaw: number?,
    -- Standing body orders last up to three ticks. Movement and riding take precedence.
    hold_body: (self: GoalMob) -> (),
    -- Shortest path to a finite yaw; speed defaults to 10 and must be in (0, 180].
    turn_body: (self: GoalMob, yaw: number, degrees_per_tick: number?) -> (),
    eye_position: vector,
    can_see: (self: GoalMob, point: vector, range: number?, fov: number?) -> boolean,
    heard: (self: GoalMob, kind: string?, sensitivity: number?) -> { HeardEvent },
    dimension: string?,
    social_id: (self: GoalMob) -> string,
    group: (self: GoalMob, slot: string) -> string?,
    set_group: (self: GoalMob, slot: string, id: string?) -> (),
    group_neighbors: (self: GoalMob, slot: string, range: number?) -> GroupNeighbors?,
    emit_signal: (self: GoalMob, kind: string, options: SignalOptions) -> boolean,
    signals: (self: GoalMob, kind: string?) -> { SocialSignal },
    reachable_area: (self: GoalMob, max_cost: number, options: ReachableAreaOptions?) -> ReachableArea?,
    -- The mob's own melee blow, dealt later in the same tick: its attack damage, held weapon and
    -- knockback. It checks neither reach nor a cooldown and does not swing the arm: do that in the goal.
    -- The last call in a callback counts. Nothing happens if the mob may not attack the target.
    attack: (self: GoalMob, target: number | NearbyEntity | PlayerInfo) -> (),
}

-- Each goal instance keeps its own self. Only plain data carries over when its definition reloads.
export type GoalDef = {
    name: string,
    flags: { GoalFlag }?,
    can_use: ((self: any, mob: GoalMob) -> boolean)?,
    can_continue: ((self: any, mob: GoalMob) -> boolean)?,
    start: ((self: any, mob: GoalMob) -> ())?,
    tick: ((self: any, mob: GoalMob) -> ())?,
    stop: ((self: any, mob: GoalMob) -> ())?,
    every: (self: any, timer_name: string, interval_ticks: number) -> boolean,
}

-- The mob of an `on_...` callback or an `entity_interact` event. It has no methods: those need a goal. Changes to
-- `data` are shared with that mob's goals.
export type EventMob = {
    id: number,
    kind: string,
    data: { [any]: any },
    position: vector?,
    -- Not in `on_hurt`:
    yaw: number?,
    pitch: number?,
    baby: boolean?,
    dimension: string?,
}

export type EntityBuilder = {
    kind: string,
    goals: (self: EntityBuilder, defs: { { any } }) -> (),
    on_spawned: (self: EntityBuilder, cb: (ev: { kind: string, position: vector, x: number, y: number, z: number, natural: boolean }) -> ()) -> (),
    -- Once in each tick of a living mob of this type, after its goals.
    on_tick: (self: EntityBuilder, cb: (mob: EventMob) -> ()) -> (),
    on_hurt: (self: EntityBuilder, cb: (mob: EventMob, hit: { causing: number }) -> ()) -> (),
    -- True: the interaction is dealt with, and the game does nothing more with it.
    on_interact: (self: EntityBuilder, cb: (mob: EventMob, player: PlayerInfo?, held: { item: string? }) -> boolean?) -> (),
    on_death: (self: EntityBuilder, cb: (mob: EventMob, cause: { causing: number }) -> ()) -> (),
}

export type ModHandle = {
    id: string,
    entity: (self: ModHandle, kind: string) -> EntityBuilder,
    command: (self: ModHandle, spec: string, perm_level: number, handler: (player: PlayerInfo?, args: { [string]: any }) -> ()) -> (),
    -- Names scripts that `/scripts reload <mod> <name>` reloads on their own, and runs them now.
    -- Each module also covers the folder of that name. Call it from init, before requiring them.
    script_set: (self: ModHandle, name: string, modules: string | { string }) -> (),
}

export type Modkit = {
    mod: (mod_id: string) -> ModHandle,
    Goal: (def: GoalDef) -> GoalDef,
    tell: (who: string, text: string) -> (),
}

-- A player table, or a player's name or UUID
export type PlayerRef = PlayerInfo | string

-- "#rgb", "#rrggbb", "#rrggbbaa", or { r, g, b [, a] } from 0 to 255
export type UiColor = string | { number }

-- Everything left out keeps Finality's dark theme.
export type UiStyle = {
    fill: UiColor?,
    stroke: UiColor?,
    stroke_width: number?,
    rounding: number?,
    padding: number?,
    spacing: number?,
    shadow: boolean?,
    text: UiColor?,
    accent: UiColor?,
    widget_fill: UiColor?,
    input_fill: UiColor?,
    font: string?, -- "monospace", "proportional" or "<mod_id>:<path>" (assets/<mod_id>/font/<path>.ttf or .otf)
    font_size: number?,
}

export type UiShape = UiColor | { fill: UiColor?, stroke: UiColor?, width: number?, rounding: number? }
export type UiLine = UiColor | { color: UiColor?, width: number?, closed: boolean?, fill: UiColor? }
export type UiText = UiColor | {
    color: UiColor?,
    size: number?,
    font: string?,
    align: ("left" | "center" | "right")?,
    advance: number?, -- puts each character in its own cell this wide
    wrap: number?, -- wraps lines at this width
}

-- Coordinates are UI points from the canvas's top-left corner.
export type UiCanvas = {
    player: PlayerInfo, -- who this is drawn for
    width: number,
    height: number,
    rect: (self: UiCanvas, x: number, y: number, w: number, h: number, style: UiShape?) -> (),
    circle: (self: UiCanvas, x: number, y: number, r: number, style: UiShape?) -> (),
    line: (self: UiCanvas, x1: number, y1: number, x2: number, y2: number, style: UiLine?) -> (),
    path: (self: UiCanvas, points: { { number } }, style: UiLine?) -> (),
    text: (self: UiCanvas, x: number, y: number, text: any, options: UiText?) -> (),
    -- "<mod_id>:<path>" is assets/<mod_id>/textures/<path>.png
    image: (self: UiCanvas, x: number, y: number, w: number, h: number, image: string, options: { tint: UiColor?, uv: { number }? }?) -> (),
    clip: (self: UiCanvas, x: number, y: number, w: number, h: number) -> (),
    unclip: (self: UiCanvas) -> (),
}

export type UiCanvasOptions = {
    keyboard: boolean?, -- take the keyboard when opened or clicked
    capture_escape: boolean?, -- receive Escape instead of letting it release the keyboard
    hover: boolean?, -- report mouse_move with no button held
    drag_zones: { { number } }?, -- { x, y, w, h } areas that move the window; negative w/h count back from the far edge
}

export type UiWindowSpec = {
    id: string, -- unique across mods: prefix it with your mod id
    title: string?,
    open: boolean?,
    pos: { number }?,
    size: { number }?,
    min_size: { number }?,
    max_size: { number }?,
    dock: ("top_left" | "top_right" | "bottom_left" | "bottom_right")?,
    closable: boolean?,
    resizable: boolean?,
    movable: boolean?,
    titlebar: boolean?,
    scroll: boolean?,
    style: UiStyle?,
    elements: { { [string]: any } }?, -- horizon.panel widgets, shown above the canvas
}

-- Fields present depend on the event; see finality/docs/scripting.md.
export type UiEvent = {
    player: PlayerInfo, -- whose window it happened in
    x: number,
    y: number,
    width: number, -- canvas size; in `resize`, the window's
    height: number,
    button: "left" | "right" | "middle",
    dragging: boolean,
    dx: number,
    dy: number,
    key: string,
    pressed: boolean,
    ["repeat"]: boolean,
    text: string,
    shift: boolean,
    ctrl: boolean,
    alt: boolean,
}

export type UiEventName =
    "click" | "mouse_down" | "mouse_up" | "mouse_move" | "scroll" | "key" | "text" | "paste"
    | "move" | "resize" | "minimize" | "restore" | "close"

export type UiWindow = {
    id: string,
    canvas: (self: UiWindow, draw: (g: UiCanvas) -> (), options: UiCanvasOptions?) -> UiWindow,
    -- `player` in these: only for that player; everyone without it.
    redraw: (self: UiWindow, player: PlayerRef?) -> (),
    on: ((self: UiWindow, name: UiEventName, cb: (e: UiEvent) -> ()) -> UiWindow)
        & ((self: UiWindow, name: "action", cb: (action: PanelAction) -> ()) -> UiWindow),
    set: (self: UiWindow, changes: { [string]: any }) -> (),
    viewers: (self: UiWindow) -> { PlayerInfo }, -- who has it open
    open: (self: UiWindow, player: PlayerRef?) -> (),
    close: (self: UiWindow, player: PlayerRef?) -> (),
    toggle: (self: UiWindow, player: PlayerRef?) -> (),
    remove: (self: UiWindow) -> (),
    set_pos: (self: UiWindow, x: number, y: number, player: PlayerRef?) -> (),
    set_size: (self: UiWindow, width: number, height: number, player: PlayerRef?) -> (),
    focus: (self: UiWindow, player: PlayerRef?) -> (),
    minimize: (self: UiWindow, player: PlayerRef?) -> (),
    restore: (self: UiWindow, player: PlayerRef?) -> (),
}

export type UiApi = {
    window: (spec: UiWindowSpec) -> UiWindow,
}

export type PanelAction = {
    player: PlayerInfo,
    panel_id: string,
    widget_id: string,
    kind: string,
    value: any?,
    command: string?,
}

export type PanelSpec = {
    id: string,
    title: string,
    open: boolean?,
    docked: ("top_left" | "top_right" | "bottom_left" | "bottom_right")?,
    closable: boolean?,
    default_pos: { number }?,
    default_size: { number }?,
    min_size: { number }?,
    max_size: { number }?,
    resizable: boolean?,
    movable: boolean?,
    titlebar: boolean?,
    scroll: boolean?,
    style: UiStyle?,
    elements: { { [string]: any } },
}

export type PanelApi = {
    -- With `player`, only that player gets, sees or loses the panel; everyone without it.
    set: (spec: PanelSpec, player: PlayerRef?) -> (),
    open: (id: string, player: PlayerRef?) -> (),
    close: (id: string, player: PlayerRef?) -> (),
    toggle: (id: string, player: PlayerRef?) -> (),
    remove: (id: string, player: PlayerRef?) -> (),
    on_action: (panel_id: string, cb: (action: PanelAction) -> ()) -> (),
}

-- A computer's screen in character cells, counted from 0.
export type ComputerScreen = {
    rows: { { { at: number, width: number, text: string, color: string?, background: string? } } },
    cursor: { row: number, column: number }?,
    locked: boolean,
    may_lock: boolean, -- this player may lock and unlock it: `horizon.computer_lock`
}
export type ComputerOptions = {
    window: UiWindow, -- its canvas needs `keyboard = true`; keys go to the computer, not to scripts
    cell: { number }, -- width and height of a character
    inset: { number }, -- space around the characters: left, top, right, bottom
}

export type HorizonApi = {
    -- Makes a block of this mod a computer. Call it while the game starts. Events, filtered by the
    -- block: computer_use(player, screen, block), computer_screen(player, screen, block) and
    -- computer_close(player, nil, block). See finality/docs/computers.md.
    computer: (block: string, options: ComputerOptions) -> (),
    -- Locks or unlocks the computer of this mod that the player uses right now. Only for who placed it and
    -- for operators. False if refused, or changed too often. `computer_screen` follows.
    computer_lock: (player: PlayerRef, locked: boolean) -> boolean,
    on: (event_name: string, cb: (...any) -> (), filter: string?) -> (),
    game_time: () -> number,
    ticks: () -> number,
    after: (ticks: number, cb: () -> ()) -> (),
    players: () -> { PlayerInfo },
    -- The world as it is now. Without `dimension` (such as "minecraft:the_nether") the one the callback's mob or player
    -- is in, otherwise the Overworld. An error while scripts load and in `on_hurt`, where there is no world to read.
    -- Rays are at most 256 blocks long, and end where nothing is loaded.
    block: (x: number, y: number, z: number, dimension: string?) -> string?,
    surface_height: (x: number, z: number, dimension: string?) -> number?,
    raycast: (player: string, range: number) -> RaycastHit?, -- from a player's eyes, by name or UUID
    raycast_blocks: (from: vector, to: vector, dimension: string?) -> RaycastHit?,
    has_line_of_sight: (from: vector, to: vector, dimension: string?) -> boolean,
    action_bar: (who: string, text: string) -> (),
    title: (who: string, slot: string, text: string) -> (),
    summon: ((dimension: string, kind: string, pos: vector) -> ())
        & ((dimension: string, kind: string, x: number, y: number, z: number) -> ()),
    give_items: (player: string, item_id: string, count: number) -> (),
    run_command: (cmd: string) -> (),
    feedback: (text: string) -> (),
    panel: PanelApi,
    ui: UiApi,
    inspect_entity: (id: number, label: string?, player: PlayerRef?) -> (),
    log: (text: string) -> (),
}

declare modkit: Modkit
declare horizon: HorizonApi
