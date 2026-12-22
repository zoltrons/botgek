/* BOTGEK control panel · client logic

   Server contract (Rust side, src/web/mod.rs):
     GET  /api/info             → { version, full_version, display_version, is_release,
                                    is_dirty, git_sha, git_tag, commits_since_tag,
                                    build_date, target, port }
     GET  /api/settings         → AppSettings (snake_case)
     POST /api/settings         → AppSettings body
     GET  /api/discord/roles    → [{ guild_id, guild_name, roles[] }]
     GET  /api/discord/channels → [{ guild_id, guild_name, channels[] }]
     GET  /api/health           → "OK"

   Scope: 'global' holds the defaults; with a server id that server's settings are edited.
   Server and channel settings are **sparse per section**: only sections the user changed on
   purpose are stored. A channel resolves in the order global → server → parent (threads
   only) → channel; categories are not inherited.

   Rule: no inline event handlers (onclick=) or inline styles in the panel, so the CSP can
   stay at script-src 'self'. */
'use strict';

async function apiFetch(path, options = {}) {
    const response = await fetch(path, {
        ...options, credentials: 'same-origin',
        headers: { ...options.headers, 'X-Botgek-Request': '1' }
    });
    if (response.status === 401) {
        window.location.replace('/login');
        throw new Error('The session has expired');
    }
    return response;
}

/* Constants: identical to the Rust defaults. */
const MODULE_KEYS = ['twitter', 'tiktok', 'instagram', 'reddit', 'bluesky', 'spotify', 'twitch', 'kick', 'xbox', 'pixiv', 'tumblr', 'facebook', 'youtube', 'letterboxd', 'miniflux', 'amazon', 'trendyol', 'hepsiburada', 'steam', 'artstation', 'ai_chat'];
const MODULE_DEFAULTS = { twitter: true, tiktok: true, instagram: true, reddit: true, bluesky: true, spotify: true, twitch: true, kick: true, xbox: true, pixiv: true, tumblr: true, facebook: true, youtube: true, letterboxd: true, miniflux: true, amazon: true, trendyol: true, hepsiburada: true, steam: true, artstation: true, ai_chat: true };
const MODULE_LABELS = {
    twitter: 'Twitter / X', tiktok: 'TikTok', instagram: 'Instagram', reddit: 'Reddit',
    bluesky: 'Bluesky', spotify: 'Spotify', twitch: 'Twitch', kick: 'Kick', xbox: 'Xbox', pixiv: 'Pixiv', tumblr: 'Tumblr',
    facebook: 'Facebook', youtube: 'YouTube', letterboxd: 'Letterboxd', miniflux: 'Miniflux', amazon: 'Amazon', trendyol: 'Trendyol', hepsiburada: 'Hepsiburada', steam: 'Steam', artstation: 'ArtStation', ai_chat: 'AI chat'
};
const AI_DEFAULTS = { model: 'openai/gpt-oss-120b', system_prompt: '' };

/* **Sections** of the server settings (sparse overrides). A pinned section replaces the
   global one as a whole; an unpinned one is inherited (no partial inheritance per field). */
const BLOCK_KEYS = ['modules', 'role_filters', 'ai', 'engine'];
const BLOCK_LABELS = { modules: 'Modules', role_filters: 'Role filter', ai: 'AI persona', engine: 'Conversion engine' };

/* Every platform uses a native card: no engine mode, fallback domain or proxy fallback. */
const ENGINE_PLATFORMS = [
    { key: 'twitter', label: 'Twitter / X' },
    { key: 'tiktok', label: 'TikTok' },
    { key: 'instagram', label: 'Instagram' },
    { key: 'reddit', label: 'Reddit' },
    { key: 'bluesky', label: 'Bluesky' },
    { key: 'spotify', label: 'Spotify' },
    { key: 'twitch', label: 'Twitch' },
    { key: 'kick', label: 'Kick' },
    { key: 'xbox', label: 'Xbox' },
    { key: 'pixiv', label: 'Pixiv' },
    { key: 'tumblr', label: 'Tumblr' },
    { key: 'facebook', label: 'Facebook' },
    { key: 'youtube', label: 'YouTube' },
    { key: 'letterboxd', label: 'Letterboxd' },
    { key: 'miniflux', label: 'Miniflux' },
    { key: 'amazon', label: 'Amazon' },
    { key: 'trendyol', label: 'Trendyol' },
    { key: 'hepsiburada', label: 'Hepsiburada' },
    { key: 'steam', label: 'Steam' },
    { key: 'artstation', label: 'ArtStation' }
];

const ENGINE_DEFAULTS = {
    max_video_mb: 100,
    show_metrics: true,
    show_timestamp: true,
    show_community_note: true,
    show_quote: true,
    auto_translate: true,
    translation_target: 'tr',
    impersonate_skip_replies: true,
    impersonate_user: true,
    delete_original: true,
    respond_to_bots: false,
    sensitive_mode: 'hide_always',
    emojis: {
        verified: '<:verified:1553709836859084841>',
        replies: '<:comment:1553712370302451782>',
        reposts: '<:rt:1553712344939495424>',
        likes: '<:like:1553712395057365102>',
        views: '<:metric:1553712416242798712>',
        translation: '<:translation:1476614397249061056>',
        twitter: '<:twitterx:1476614201207292035>',
        instagram: '<:instagram:1558099674731122758>',
    reddit: '<:reddit:1558112156195495956>',
        quote: '<:quote:1572273095950213192>'
    }
};

/* Readable names of the emoji fields (for hints and the change summary). */
const EMOJI_FIELDS = [
    { key: 'verified', label: 'verified mark' },
    { key: 'replies', label: 'reply' },
    { key: 'reposts', label: 'repost' },
    { key: 'likes', label: 'like' },
    { key: 'views', label: 'views' },
    { key: 'translation', label: 'translation note' },
    { key: 'twitter', label: 'X logo' },
    { key: 'instagram', label: 'Instagram logo' },
    { key: 'reddit', label: 'Reddit logo' },
    { key: 'quote', label: 'quote' }
];

/* Labels shown instead of paths in the change summary. */
const DIFF_LABELS = {
    'ai.model': 'AI model',
    'ai.system_prompt': 'AI persona',
    'engine.max_video_mb': 'Max. video size',
    'engine.show_metrics': 'Engagement metrics',
    'engine.show_timestamp': 'Post date',
    'engine.show_community_note': 'Community note',
    'engine.show_quote': 'Quoted post',
    'engine.auto_translate': 'Automatic translation',
    'engine.impersonate_user': 'Impersonation',
    'engine.impersonate_skip_replies': 'Keep replies as replies',
    'engine.delete_original': 'Delete the original message',
    'engine.respond_to_bots': 'Respond to bot messages',
    'engine.sensitive_mode': 'Sensitive content mode'
};

/* State */
let BOTGEK_INFO = {
    version: '', full_version: '', display_version: '',
    is_release: false, is_dirty: false, git_sha: '', git_tag: null,
    commits_since_tag: null, build_date: '', target: '',
    port: null
};
let appSettings = {
    modules: Object.assign({}, MODULE_DEFAULTS),
    role_filters: {},
    ai: Object.assign({}, AI_DEFAULTS),
    engine: JSON.parse(JSON.stringify(ENGINE_DEFAULTS)),
    guilds: {}
};
let activeServer = 'global';
let activeChannel = null;
/* Client-side **sparse mirror**: server id → pinned sections
   (`{ engine: true, modules: true }`). Never sent; `buildGuildsPayload` builds the body from
   it when saving. */
let rawOverrides = {};
/* Channel part of the sparse body from the server; kept so that saved channels and unknown
   channel ids are not lost even when the API is offline. */
let rawGuildPayload = {};
let channelConfigs = {};
let currentModule = 'twitter';
let rawGuildsList = [];
let rawChannelsList = [];
let channelsLoaded = false;
let channelFetchError = false;
let discordRoles = [];
let rolesLoaded = false;
let dirty = false;
let savedSnapshot = '';
let pickerCursor = -1;
let modalAction = null;
/* Element focused when the confirmation dialog opened: focus returns to it. */
let modalReturnFocus = null;
/* Timer that reverts the in-place "Saved" confirmation. */
let saveConfirmTimer = null;
/* Revision of the settings at load time (`ETag`): a save sends it as `If-Match`, and the server
   answers 412 if another tab saved in the meantime. */
let settingsRevision = null;
let toastTimer = null;
let editRevision = 0;

MODULE_KEYS.forEach(m => { appSettings.role_filters[m] = { mode: 'disabled', roles: [] }; });

/* Small helpers */
const $ = (id) => document.getElementById(id);
const qs = (selector) => document.querySelector(selector);
const qsa = (selector) => Array.prototype.slice.call(document.querySelectorAll(selector));

function prefersReducedMotion() {
    return !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
}

function clampInt(value, fallback, min, max) {
    const n = parseInt(value, 10);
    if (Number.isNaN(n)) return fallback;
    const lo = parseInt(min, 10);
    const hi = parseInt(max, 10);
    return Math.min(Number.isNaN(hi) ? n : hi, Math.max(Number.isNaN(lo) ? n : lo, n));
}

function scrollToSection(id) {
    const el = $(id);
    if (!el) return;
    el.scrollIntoView({ behavior: prefersReducedMotion() ? 'auto' : 'smooth', block: 'start' });
}

/* Settings object */

/* Fills missing fields (old records, hand-edited settings.json, partial server settings) with
   the defaults; reading a missing field would break the panel. */
function ensureConfigShape(cfg) {
    cfg.modules = cfg.modules || {};
    MODULE_KEYS.forEach(key => {
        if (cfg.modules[key] === undefined) cfg.modules[key] = MODULE_DEFAULTS[key];
    });
    cfg.role_filters = cfg.role_filters || {};
    MODULE_KEYS.forEach(m => {
        const filter = cfg.role_filters[m];
        if (!filter) cfg.role_filters[m] = { mode: 'disabled', roles: [] };
        else {
            if (!filter.mode) filter.mode = 'disabled';
            if (!Array.isArray(filter.roles)) filter.roles = [];
        }
    });
    cfg.ai = cfg.ai || {};
    Object.keys(AI_DEFAULTS).forEach(key => {
        if (cfg.ai[key] === undefined) cfg.ai[key] = AI_DEFAULTS[key];
    });
    getEngineConfig(cfg);
    return cfg;
}

/* Brings engine settings (including the old `components_v2` field) to the current schema. */
function getEngineConfig(cfg) {
    cfg.engine = cfg.engine || {};
    const engine = cfg.engine;
    // Old records may still have removed proxy fields; they are not sent back to the server.
    delete engine.modes;
    delete engine.domains;
    delete engine.fallback_to_proxy;
    delete engine.twitter_source;
    delete engine.max_images;
    if (!engine.emojis) engine.emojis = Object.assign({}, ENGINE_DEFAULTS.emojis);
    EMOJI_FIELDS.forEach(field => {
        if (engine.emojis[field.key] === undefined || engine.emojis[field.key] === null) {
            engine.emojis[field.key] = ENGINE_DEFAULTS.emojis[field.key];
        }
    });
    ['max_video_mb', 'show_metrics',
      'show_timestamp', 'show_community_note', 'show_quote', 'auto_translate',
      'impersonate_user', 'impersonate_skip_replies', 'delete_original', 'respond_to_bots', 'sensitive_mode'].forEach(field => {
         if (engine[field] === undefined || engine[field] === null) engine[field] = ENGINE_DEFAULTS[field];
     });
    if (typeof engine.respond_to_bots !== 'boolean') engine.respond_to_bots = ENGINE_DEFAULTS.respond_to_bots;
    if (engine.sensitive_mode !== 'hide_always' && engine.sensitive_mode !== 'allow_in_nsfw') engine.sensitive_mode = ENGINE_DEFAULTS.sensitive_mode;
    if (typeof engine.translation_target !== 'string' || !/^[a-z][a-z0-9-]{1,15}$/i.test(engine.translation_target)) engine.translation_target = ENGINE_DEFAULTS.translation_target;
    delete engine.components_v2;
    return engine;
}

function clone(value) {
    return JSON.parse(JSON.stringify(value));
}

/* **Single resolution (same semantics as `AppSettings::layered` in Rust):** a section comes from
   the override **as a whole** if present, otherwise from global. Exception: empty model/persona
   fields of the AI block are filled from global. */
function resolveSettings(global, override) {
    const over = override || {};
    const pickBlock = (key) => clone(over[key] !== undefined && over[key] !== null ? over[key] : global[key]);
    const resolved = {
        modules: pickBlock('modules'),
        role_filters: pickBlock('role_filters'),
        ai: pickBlock('ai'),
        engine: pickBlock('engine')
    };
    if (!resolved.ai.system_prompt || !resolved.ai.system_prompt.trim()) resolved.ai.system_prompt = global.ai.system_prompt;
    if (!resolved.ai.model || !resolved.ai.model.trim()) resolved.ai.model = global.ai.model;
    return resolved;
}

function isThreadChannel(channel) {
    return !!channel && ['public_thread', 'private_thread', 'news_thread'].indexOf(String(channel.kind || '').toLowerCase()) > -1;
}

function normalizeChannel(channel) {
    const item = channel || {};
    return {
        id: String(item.id || ''),
        name: String(item.name || item.id || 'channel'),
        kind: String(item.kind || 'text').toLowerCase(),
        parent_id: item.parent_id === null || item.parent_id === undefined ? null : String(item.parent_id),
        nsfw: !!item.nsfw
    };
}

/* Channels resolve in the same order as in the backend. A category (or forum) is not a parent;
   only Discord thread types inherit through parent_id. */
function resolveChannelSettings(global, guildOverride, parentOverride, channelOverride, channel) {
    let resolved = ensureConfigShape(resolveSettings(global, guildOverride));
    if (isThreadChannel(channel)) resolved = ensureConfigShape(resolveSettings(resolved, parentOverride));
    return ensureConfigShape(resolveSettings(resolved, channelOverride));
}

function channelById(guildId, channelId) {
    const guild = rawChannelsList.filter(item => String(item.guild_id) === String(guildId))[0];
    if (!guild) return null;
    return (guild.channels || []).map(normalizeChannel).filter(item => item.id === String(channelId))[0] || null;
}

function sparseGuildFor(guildId) {
    const full = appSettings.guilds && appSettings.guilds[guildId];
    const pins = rawOverrides[guildId] || {};
    const sparse = {};
    BLOCK_KEYS.forEach(key => {
        if (pins[key] && full && full[key] !== undefined) {
            sparse[key] = key === 'ai' && rawGuildPayload[guildId] ? rawGuildPayload[guildId].ai : full[key];
        }
    });
    return sparse;
}

function sparseChannelFor(guildId, channelId) {
    const full = channelConfigs[guildId] && channelConfigs[guildId][channelId];
    const pins = rawOverrides[guildId] && rawOverrides[guildId].channels && rawOverrides[guildId].channels[channelId];
    const sparse = {};
    BLOCK_KEYS.forEach(key => {
        if (pins && pins[key] && full && full[key] !== undefined) {
            const raw = rawGuildPayload[guildId] && rawGuildPayload[guildId].channels && rawGuildPayload[guildId].channels[channelId];
            sparse[key] = key === 'ai' && raw ? raw.ai : full[key];
        }
    });
    return sparse;
}

function inheritanceSource(blockKey, guildId, channelId) {
    if (!guildId || !channelId) return 'global';
    const channel = channelById(guildId, channelId);
    const pins = rawOverrides[guildId] || {};
    const channelPins = pins.channels && pins.channels[channelId];
    if (channelPins && channelPins[blockKey]) return 'channel';
    if (isThreadChannel(channel) && channel.parent_id) {
        const parentPins = pins.channels && pins.channels[channel.parent_id];
        if (parentPins && parentPins[blockKey]) return 'parent channel';
    }
    return pins[blockKey] ? 'server' : 'global';
}

/* The server's **pinned sections** (client-side sparse mirror). null in the global scope. */
function overrideOf(guildId) {
    return (guildId !== 'global' && rawOverrides[guildId]) ? rawOverrides[guildId] : null;
}

function channelOverrideOf(guildId, channelId) {
    const guild = overrideOf(guildId);
    return guild && guild.channels && guild.channels[channelId] ? guild.channels[channelId] : null;
}

/* Working copy of the scope: global itself, or for a server an **independent** copy of the
   global+override resolution. A server without a record gets a copy too, so the global settings
   are never mutated (inherited values are visible but not written until saved). */
function getActiveConfig() {
    if (activeServer === 'global') return ensureConfigShape(appSettings);
    if (!appSettings.guilds) appSettings.guilds = {};
    if (!appSettings.guilds[activeServer]) {
        appSettings.guilds[activeServer] = resolveSettings(ensureConfigShape(appSettings), null);
    }
    const global = ensureConfigShape(appSettings);
    const guildSparse = sparseGuildFor(activeServer);
    const guildConfig = appSettings.guilds[activeServer];
    const guildResolved = resolveSettings(global, guildSparse);
    BLOCK_KEYS.forEach(key => {
        if (!rawOverrides[activeServer] || !rawOverrides[activeServer][key] || key === 'ai') {
            syncConfigObject(guildConfig[key], guildResolved[key]);
        }
    });
    if (!activeChannel) return ensureConfigShape(guildConfig);

    if (!channelConfigs[activeServer]) channelConfigs[activeServer] = {};
    if (!channelConfigs[activeServer][activeChannel]) channelConfigs[activeServer][activeChannel] = ensureConfigShape({});
    const channel = channelById(activeServer, activeChannel);
    const parentSparse = channel && channel.parent_id ? sparseChannelFor(activeServer, channel.parent_id) : {};
    const channelSparse = sparseChannelFor(activeServer, activeChannel);
    const channelConfig = channelConfigs[activeServer][activeChannel];
    const resolved = resolveChannelSettings(global, guildSparse, parentSparse, channelSparse, channel);
    const pins = channelOverrideOf(activeServer, activeChannel) || {};
    BLOCK_KEYS.forEach(key => {
        if (!pins[key] || key === 'ai') syncConfigObject(channelConfig[key], resolved[key]);
    });
    return ensureConfigShape(channelConfig);
}

/* Preserve block/filter/array identities while refreshing inherited values. */
function syncConfigObject(target, source) {
    Object.keys(target).forEach(key => { if (!(key in source)) delete target[key]; });
    Object.keys(source).forEach(key => {
        const value = source[key];
        if (Array.isArray(value) && Array.isArray(target[key])) target[key].splice(0, target[key].length, ...value);
        else if (value && typeof value === 'object' && target[key] && typeof target[key] === 'object') syncConfigObject(target[key], value);
        else target[key] = clone(value);
    });
}

/* Was this section changed **on purpose** in that server? */
function isBlockOverridden(blockKey) {
    if (activeServer === 'global') return false;
    if (activeChannel) {
        const channel = channelOverrideOf(activeServer, activeChannel);
        return !!(channel && channel[blockKey]);
    }
    const override = overrideOf(activeServer);
    return !!(override && override[blockKey]);
}

/* A server counts as custom if at least one section is pinned, not merely because it has a record. */
function isServerCustomized(guildId) {
    const override = overrideOf(guildId);
    return !!override && (BLOCK_KEYS.some(key => !!override[key]) || !!(override.channels && Object.keys(override.channels).length));
}

/* Pins the section on its first edit (inherited → custom). The value is read from the working copy
   and the block is written **in full** (`GuildOverride` contract: a missing subkey falls back to the
   code default, not to the current global value).

   The order matters: **pin first, then read.** `getActiveConfig()` refreshes unpinned sections with
   resolved (inherited) values; called before pinning it would erase the edit the user just made to
   the model (e.g. a role added to the list, which cannot be read back from the DOM) and the edit
   would never reach the save body. */
function ensureBlockOverridden(blockKey) {
    if (activeServer === 'global') return;
    if (isBlockOverridden(blockKey)) return;
    if (!rawGuildPayload[activeServer]) rawGuildPayload[activeServer] = { channels: {} };
    if (!rawGuildPayload[activeServer].channels) rawGuildPayload[activeServer].channels = {};
    if (!rawOverrides[activeServer]) rawOverrides[activeServer] = {};
    if (activeChannel) {
        if (!rawOverrides[activeServer].channels) rawOverrides[activeServer].channels = {};
        if (!rawOverrides[activeServer].channels[activeChannel]) rawOverrides[activeServer].channels[activeChannel] = {};
        rawOverrides[activeServer].channels[activeChannel][blockKey] = true;
        if (!rawGuildPayload[activeServer].channels[activeChannel]) rawGuildPayload[activeServer].channels[activeChannel] = {};
    } else if (!rawOverrides[activeServer][blockKey]) {
        rawOverrides[activeServer][blockKey] = true;
    }
    // Only the AI block takes its initial value from the working copy; `commitDomToActiveConfig`
    // reads the other sections from the DOM again.
    if (blockKey !== 'ai') return;
    const cfg = getActiveConfig();
    if (activeChannel) rawGuildPayload[activeServer].channels[activeChannel].ai = clone(cfg.ai);
    else rawGuildPayload[activeServer].ai = clone(cfg.ai);
}

/* Resets a section to global: refreshes its values and removes the pin. */
function resetBlockToGlobal(blockKey) {
    if (activeServer === 'global') return;
    const cfg = getActiveConfig();
    if (activeChannel) {
        const channel = channelById(activeServer, activeChannel);
        const guildSparse = sparseGuildFor(activeServer);
        const parentSparse = channel && channel.parent_id ? sparseChannelFor(activeServer, channel.parent_id) : {};
        cfg[blockKey] = clone(resolveChannelSettings(ensureConfigShape(appSettings), guildSparse, parentSparse, {}, channel)[blockKey]);
        const channelPins = rawOverrides[activeServer] && rawOverrides[activeServer].channels && rawOverrides[activeServer].channels[activeChannel];
        if (channelPins) {
            delete channelPins[blockKey];
            if (!Object.keys(channelPins).length) delete rawOverrides[activeServer].channels[activeChannel];
        }
        if (rawOverrides[activeServer] && rawOverrides[activeServer].channels && !Object.keys(rawOverrides[activeServer].channels).length) delete rawOverrides[activeServer].channels;
    } else {
        cfg[blockKey] = clone(ensureConfigShape(appSettings)[blockKey]);
        if (rawOverrides[activeServer]) {
            delete rawOverrides[activeServer][blockKey];
            if (!Object.keys(rawOverrides[activeServer]).some(key => key === 'channels' || rawOverrides[activeServer][key])) delete rawOverrides[activeServer];
        }
    }
    markDirty();
    refreshScope();
    renderUI();
    showToast(BLOCK_LABELS[blockKey] + ' · reset to global');
}

function getCurFilter() {
    const cfg = getActiveConfig();
    if (!cfg.role_filters) cfg.role_filters = {};
    if (!cfg.role_filters[currentModule]) cfg.role_filters[currentModule] = { mode: 'disabled', roles: [] };
    return cfg.role_filters[currentModule];
}

/* Turns the body from the server into the working model: global settings get the full schema, server
   records become a **sparse mirror + resolved full copy**. */
function normalizeFromServer(data) {
    const global = ensureConfigShape({
        modules: Object.assign({}, MODULE_DEFAULTS, (data && data.modules) || {}),
        role_filters: (data && data.role_filters) || {},
        ai: Object.assign({}, AI_DEFAULTS, (data && data.ai) || {}),
        engine: (data && data.engine) || {}
    });
    MODULE_KEYS.forEach(m => {
        if (!global.role_filters[m]) global.role_filters[m] = { mode: 'disabled', roles: [] };
    });

    rawOverrides = {};
    rawGuildPayload = {};
    channelConfigs = {};
    const guilds = {};
    const rawGuilds = (data && data.guilds) || {};
    Object.keys(rawGuilds).forEach(guildId => {
        const sparse = rawGuilds[guildId] || {};
        const pinned = {};
        BLOCK_KEYS.forEach(block => {
            if (sparse[block] !== undefined && sparse[block] !== null) pinned[block] = true;
        });
        const channels = sparse.channels && typeof sparse.channels === 'object' ? sparse.channels : {};
        const channelPins = {};
        Object.keys(channels).forEach(channelId => {
            const channel = channels[channelId] || {};
            const cp = {};
            BLOCK_KEYS.forEach(block => {
                if (channel[block] !== undefined && channel[block] !== null) cp[block] = true;
            });
            // Empty channel maps are retained: they are meaningful saved/offline scopes.
            channelPins[String(channelId)] = cp;
        });
        // Channel-only guild records must remain in the model and payload.
        if (Object.keys(pinned).length || Object.keys(channelPins).length || sparse.channels !== undefined) {
            rawOverrides[guildId] = pinned;
            if (Object.keys(channelPins).length || sparse.channels !== undefined) rawOverrides[guildId].channels = channelPins;
            rawGuildPayload[guildId] = { ai: clone(sparse.ai || {}), channels: clone(channels) };
            guilds[guildId] = ensureConfigShape(resolveSettings(global, sparse));
            channelConfigs[guildId] = {};
            Object.keys(channels).forEach(channelId => {
                channelConfigs[guildId][String(channelId)] = resolveChannelSettings(global, sparse, {}, channels[channelId], null);
            });
            guilds[guildId].channels = channelConfigs[guildId];
            return;
        }
        // No pinned block and no channel map means there is no sparse guild record.
        return;
    });

    return {
        modules: global.modules,
        role_filters: global.role_filters,
        ai: global.ai,
        engine: global.engine,
        guilds
    };
}

/* **Sparse** body of the server records: only pinned sections are written. */
function buildGuildsPayload() {
    const out = {};
    const guildIds = {};
    Object.keys(appSettings.guilds || {}).forEach(id => { guildIds[id] = true; });
    Object.keys(rawGuildPayload || {}).forEach(id => { guildIds[id] = true; });
    Object.keys(rawOverrides || {}).forEach(id => { guildIds[id] = true; });
    Object.keys(guildIds).forEach(guildId => {
        const pinned = rawOverrides[guildId];
        const full = appSettings.guilds[guildId] || resolveSettings(ensureConfigShape(appSettings), null);
        const sparse = {};
        BLOCK_KEYS.forEach(block => {
            if (pinned && pinned[block]) sparse[block] = block === 'ai' ? rawGuildPayload[guildId].ai : full[block];
        });
        const originalChannels = rawGuildPayload[guildId] && rawGuildPayload[guildId].channels || {};
        const channelPins = pinned && pinned.channels || {};
        const channelIds = {};
        Object.keys(originalChannels).forEach(id => { channelIds[id] = true; });
        Object.keys(channelPins).forEach(id => { channelIds[id] = true; });
        if (channelConfigs[guildId]) Object.keys(channelConfigs[guildId]).forEach(id => { channelIds[id] = true; });
        const channels = {};
        Object.keys(channelIds).forEach(channelId => {
            const cpins = channelPins[channelId] || {};
            const fullChannel = channelConfigs[guildId] && channelConfigs[guildId][channelId];
            const original = originalChannels[channelId] || {};
            const channelSparse = {};
            BLOCK_KEYS.forEach(block => {
                if (cpins[block] && fullChannel && fullChannel[block] !== undefined) channelSparse[block] = block === 'ai' ? original.ai : fullChannel[block];
                else if (cpins[block] && original[block] !== undefined) channelSparse[block] = original[block];
            });
            // Keep an offline/unknown channel key and all already pinned blocks intact.
            if (Object.keys(channelSparse).length) channels[channelId] = channelSparse;
        });
        if (Object.keys(channels).length) sparse.channels = channels;
        if (Object.keys(sparse).length) out[guildId] = sparse;
    });
    return out;
}

/* Body the panel sends to the server. The dirty comparison uses it too, so pinning a section
   counts as a real change. */
function buildPayload() {
    return {
        modules: appSettings.modules,
        role_filters: appSettings.role_filters,
        ai: appSettings.ai,
        engine: appSettings.engine,
        guilds: buildGuildsPayload()
    };
}

/* Change tracking: a read-only comparison of the leaves, used for the warning when the tab closes
   and for the "N fields changed" summary. */

function flatten(value, prefix, out) {
    if (value === null || typeof value !== 'object') {
        out[prefix] = JSON.stringify(value);
        return out;
    }
    if (Array.isArray(value)) {
        out[prefix] = JSON.stringify(value);
        return out;
    }
    Object.keys(value).forEach(key => flatten(value[key], prefix ? prefix + '.' + key : key, out));
    return out;
}

function changedFields() {
    if (!savedSnapshot) return [];
    const before = flatten(JSON.parse(savedSnapshot), '', {});
    const now = flatten(buildPayload(), '', {});
    const keys = {};
    Object.keys(before).forEach(k => { keys[k] = true; });
    Object.keys(now).forEach(k => { keys[k] = true; });
    return Object.keys(keys).filter(k => before[k] !== now[k]);
}

function labelFor(path) {
    const parts = path.split('.');
    if (parts[0] === 'guilds' && parts.length > 2) return labelFor(parts.slice(2).join('.'));
    if (DIFF_LABELS[path]) return DIFF_LABELS[path];
    const last = parts[parts.length - 1];
    if (parts[0] === 'modules') return 'Module: ' + (MODULE_LABELS[last] || last);
    if (parts[0] === 'role_filters') {
        const mod = MODULE_LABELS[parts[1]] || parts[1];
        if (last === 'mode') return 'Filter mode: ' + mod;
        if (last === 'roles') return 'Role list: ' + mod;
    }
    if (parts.indexOf('emojis') > -1) {
        const field = EMOJI_FIELDS.filter(f => f.key === last)[0];
        if (field) return 'Emoji: ' + field.label;
    }
    return path;
}

function markDirty() {
    dirty = true;
    editRevision++;
}

/* Save state: the rail indicator + the save bar on narrow screens. */
function updateDirtyUI() {
    const changes = dirty ? changedFields() : [];
    const line = $('dirty-indicator');
    const text = $('dirty-text');
    if (line) line.classList.toggle('is-dirty', dirty);
    if ($('dirty-led')) $('dirty-led').dataset.state = dirty ? 'pending' : 'ok';
    if (text) text.textContent = dirty ? changes.length + ' fields changed' : 'saved';

    const dock = $('dock');
    if (!dock) return;
    if (dirty) {
        const names = changes.map(labelFor);
        const head = names.slice(0, 3).join(' · ');
        const rest = names.length > 3 ? ' +' + (names.length - 3) : '';
        $('dock-text').textContent = 'unsaved: ' + (head || 'changes') + rest;
    }
    dock.hidden = !dirty;
}

/* A switch in a settings row **points at** the row's title and hint, so screen readers announce the
   short name together with the reason. The `aria-label` in the HTML is only a fallback without
   JavaScript and is removed once the link is set. The ids are generated here, so a new card needs
   no hand-written ids. */
function wireSwitchLabels() {
    qsa('[data-engine-switch]').forEach(input => {
        const tile = input.closest('.tile');
        if (!tile) return;
        const key = input.dataset.engineSwitch || 'x';
        const title = tile.querySelector('.tile-name');
        const hint = tile.querySelector('.tile-hint');
        if (title) {
            if (!title.id) title.id = 'tile-title-' + key;
            input.setAttribute('aria-labelledby', title.id);
        }
        if (hint) {
            if (!hint.id) hint.id = 'tile-hint-' + key;
            input.setAttribute('aria-describedby', hint.id);
        }
        if (title && hint) input.removeAttribute('aria-label');
    });
}

/* A field changed: pins its **section** in that server (inherited → custom) and marks it dirty.
   The caller passes `blockKey` (each section reports its own controls). */
function onConfigModified(blockKey) {
    const firstPin = blockKey && activeServer !== 'global' && !isBlockOverridden(blockKey);
    if (firstPin) {
        ensureBlockOverridden(blockKey);
    }
    // Commit before any refresh can read the effective configuration again.
    commitDomToActiveConfig(blockKey);
    if (firstPin) refreshScope();
    markDirty();
    updateDirtyUI();
}

/* DOM ↔ settings mapping. The data-* attributes and ids are the only source: a new field needs just an
   element in index.html and a key in the matching list here. */

function readModulesDom() {
    const modules = {};
    MODULE_KEYS.forEach(key => {
        const box = $('mod-' + key);
        modules[key] = box ? !!box.checked : !!MODULE_DEFAULTS[key];
    });
    return modules;
}

function writeModulesDom(modules) {
    MODULE_KEYS.forEach(key => {
        const box = $('mod-' + key);
        if (box) box.checked = !!modules[key];
    });
}

function readAiDom() {
    const model = ($('ai-model-box').value || '').trim();
    return {
        model: model || (activeServer === 'global' ? AI_DEFAULTS.model : ''),
        system_prompt: ($('ai-prompt-box').value || '').trim()
    };
}

function writeAiDom(ai) {
    if ($('ai-model-box')) $('ai-model-box').value = ai.model || '';
    if ($('ai-prompt-box')) $('ai-prompt-box').value = ai.system_prompt || '';
}

function readEngineDom(engine) {
    qsa('[data-engine-switch]').forEach(el => { engine[el.dataset.engineSwitch] = !!el.checked; });
    qsa('[data-engine-range]').forEach(el => {
        const key = el.dataset.engineRange;
        engine[key] = clampInt(el.value, ENGINE_DEFAULTS[key], el.min, el.max);
    });
    qsa('[data-emoji-key]').forEach(el => { engine.emojis[el.dataset.emojiKey] = el.value.trim(); });
    const translationTarget = $('engine-translation-target');
    if (translationTarget) engine.translation_target = translationTarget.value.trim().toLowerCase() || ENGINE_DEFAULTS.translation_target;
    const sensitive = $('engine-sensitive-mode');
    if (sensitive) engine.sensitive_mode = sensitive.value === 'allow_in_nsfw' ? 'allow_in_nsfw' : 'hide_always';
}

function writeEngineDom(engine) {
    ENGINE_PLATFORMS.forEach(p => updateEngineNote(p.key));
    qsa('[data-engine-switch]').forEach(el => {
        const value = engine[el.dataset.engineSwitch];
        if (typeof value === 'boolean') el.checked = value;
    });
    qsa('[data-engine-range]').forEach(el => {
        const value = engine[el.dataset.engineRange];
        if (typeof value === 'number') el.value = value;
    });
    qsa('[data-emoji-key]').forEach(el => {
        const key = el.dataset.emojiKey;
        el.value = engine.emojis[key] || '';
        el.placeholder = ENGINE_DEFAULTS.emojis[key] || '';
    });
    const translationTarget = $('engine-translation-target');
    if (translationTarget) translationTarget.value = engine.translation_target || ENGINE_DEFAULTS.translation_target;
    const sensitive = $('engine-sensitive-mode');
    if (sensitive) sensitive.value = engine.sensitive_mode === 'allow_in_nsfw' ? 'allow_in_nsfw' : 'hide_always';
}

/* Collects the body for the server from the DOM. */
function commitDomToActiveConfig(blockKey) {
    const cfg = getActiveConfig();
    const writable = key => (!blockKey || blockKey === key) && (activeServer === 'global' || isBlockOverridden(key));
    if (writable('modules')) Object.assign(cfg.modules, readModulesDom());
    if (writable('engine')) readEngineDom(cfg.engine);
    if (writable('role_filters')) cfg.role_filters[currentModule].mode = getFilterModeDom();
    // AI input events commit immediately. Scope switches/saves must not turn a
    // displayed inherited value into a pinned value for a saved empty field.
    if (blockKey === 'ai' && writable('ai')) {
        const values = readAiDom();
        if (activeServer === 'global') Object.assign(cfg.ai, values);
        else {
            const raw = activeChannel ? rawGuildPayload[activeServer].channels[activeChannel].ai : rawGuildPayload[activeServer].ai;
            Object.keys(values).forEach(key => {
                if (values[key] !== cfg.ai[key]) raw[key] = values[key];
            });
        }
    }
    return cfg;
}

/* View updates */

function updateModuleUI() {
    const modules = readModulesDom();
    let active = 0;
    MODULE_KEYS.forEach(key => {
        const on = !!modules[key];
        if (on) active++;
        const label = $('status-' + key);
        if (label) {
            label.textContent = on ? 'Active' : 'Off';
            label.classList.toggle('is-on', on);
        }
    });
    if ($('active-modules-count')) $('active-modules-count').textContent = active + '/' + MODULE_KEYS.length + ' active';
    if ($('nav-count-modules')) $('nav-count-modules').textContent = active + '/' + MODULE_KEYS.length;
    const hint = $('module-disabled-hint');
    if (hint) hint.hidden = !!modules[currentModule];
    updateNavCounts();
}

function updateModuleBadges() {
    const cfg = getActiveConfig();
    MODULE_KEYS.forEach(key => {
        const badge = $('badge-' + key);
        if (!badge) return;
        const filter = cfg.role_filters[key] || { mode: 'disabled', roles: [] };
        const count = (filter.roles || []).length;
        if (filter.mode === 'blacklist') {
            badge.textContent = 'blocklist · ' + count;
            badge.dataset.tone = 'blacklist';
        } else if (filter.mode === 'allowlist') {
            badge.textContent = 'allowlist · ' + count;
            badge.dataset.tone = 'allowlist';
        } else {
            badge.textContent = 'no filter';
            delete badge.dataset.tone;
        }
    });
}

function updateNavCounts() {
    const cfg = getActiveConfig();
    const filtered = MODULE_KEYS.filter(k => {
        const f = cfg.role_filters[k];
        return f && f.mode !== 'disabled';
    }).length;
    if ($('nav-count-roles')) $('nav-count-roles').textContent = filtered + '/' + MODULE_KEYS.length;
    const model = (cfg.ai.model || '').split('/').pop();
    const state = cfg.modules.ai_chat ? (model || 'ready') : 'module off';
    if ($('nav-count-ai')) $('nav-count-ai').textContent = state;
    if ($('ai-state')) $('ai-state').textContent = state;
}

/* Engine row: every platform uses a fixed native card. */
function updateEngineNote(key) {
    const note = $('engine-note-' + key);
    if (note) {
        note.textContent = 'native embed';
        note.dataset.on = 'true';
    }
}

function updateEngineSummary() {
    const engine = getEngineConfig(getActiveConfig());
    const nativeCount = ENGINE_PLATFORMS.length;
    const video = $('engine-max-video');
    if (video && $('engine-max-video-value')) $('engine-max-video-value').textContent = video.value + ' MB';

    const parts = [nativeCount + '/' + ENGINE_PLATFORMS.length + ' native'];
    parts.push('V2 card');
    if (engine.impersonate_user) parts.push('impersonation');
    if (engine.auto_translate) parts.push('automatic translation');
    if ($('engine-summary')) $('engine-summary').textContent = parts.join(' · ');
    if ($('nav-count-engine')) $('nav-count-engine').textContent = nativeCount + '/' + ENGINE_PLATFORMS.length;
}

/* Address in the module row: every platform uses a native card. */
function updatePlatformHosts() {
    qsa('[data-host-key]').forEach(el => { el.textContent = 'native embed · read by the bot'; });
}

/* Dependencies between engine fields. "Keep replies as replies" matters only while "Impersonate the
   user" is on (`should_impersonate = impersonate_user && !(isReply && impersonate_skip_replies)`);
   otherwise the field is disabled so nobody changes a setting without effect. */
function updateEngineDependencies() {
    const engine = getEngineConfig(getActiveConfig());
    qsa('[data-engine-switch="impersonate_skip_replies"]').forEach(el => {
        el.disabled = !engine.impersonate_user;
        const tile = el.closest('.tile');
        if (tile) tile.classList.toggle('is-disabled', el.disabled);
        el.title = el.disabled ? '"Impersonate the user" is off: this setting has no effect' : '';
    });
}

function updateCharCount() {
    const box = $('ai-prompt-box');
    if (box && $('char-counter')) $('char-counter').textContent = box.value.length + ' / 4000';
}

function updatePresetChips() {
    const model = ($('ai-model-box').value || '').trim();
    qsa('[data-model-preset]').forEach(btn => btn.classList.toggle('is-active', btn.dataset.modelPreset === model));
}

/* Role filter studio */

function getFilterModeDom() {
    const checked = qs('input[name="filter-mode"]:checked');
    return checked ? checked.value : 'disabled';
}

function updateFilterModeUI(mode) {
    const badge = $('filter-mode-badge');
    if (badge) {
        badge.textContent = mode === 'blacklist' ? 'blocklist' : (mode === 'allowlist' ? 'allowlist' : 'disabled');
    }
    if ($('role-count')) $('role-count').textContent = (getCurFilter().roles || []).length + ' roles';
}

function selectStudioModule(key) {
    currentModule = key;
    qsa('[data-studio-module]').forEach(btn => {
        const on = btn.dataset.studioModule === key;
        btn.classList.toggle('is-active', on);
        btn.setAttribute('aria-selected', on ? 'true' : 'false');
        btn.tabIndex = on ? 0 : -1;
    });
    const panel = $('studio-panel');
    if (panel) panel.setAttribute('aria-labelledby', 'modtab-' + key);

    const filter = getCurFilter();
    const mode = filter.mode || 'disabled';
    qsa('input[name="filter-mode"]').forEach(radio => { radio.checked = radio.value === mode; });
    updateFilterModeUI(mode);
    updateModuleBadges();
    renderRoleChips();
    renderRolePickerList($('role-search-input') ? $('role-search-input').value : '');

    const hint = $('module-disabled-hint');
    if (hint) hint.hidden = !!readModulesDom()[key];
}

function setModelPreset(model) {
    if ($('ai-model-box')) $('ai-model-box').value = model;
    onConfigModified('ai');
    updatePresetChips();
    updateNavCounts();
}

/* Role chips */
function renderRoleChips() {
    const container = $('chips-container');
    if (!container) return;
    container.textContent = '';
    const roles = getCurFilter().roles || [];

    if (!roles.length) {
        const hint = document.createElement('span');
        hint.className = 'chips-empty';
        hint.textContent = 'No roles added for this module.';
        container.appendChild(hint);
        updateFilterModeUI(getFilterModeDom());
        return;
    }

    roles.forEach((roleId, index) => {
        const matched = discordRoles.filter(r => r.id === roleId)[0];
        const chip = document.createElement('span');
        chip.className = 'chip-role';
        chip.title = matched ? '@' + matched.name + ' · ' + roleId : 'Role not found: ' + roleId;

        const dot = document.createElement('span');
        dot.className = 'role-dot';
        if (matched) dot.style.setProperty('--role-color', matched.color);
        chip.appendChild(dot);

        const main = document.createElement('span');
        main.className = 'role-main';
        const name = document.createElement('span');
        name.textContent = matched ? '@' + matched.name : '#' + roleId;
        main.appendChild(name);
        const sub = document.createElement('span');
        sub.className = 'chip-role-id';
        sub.textContent = matched ? roleId : 'not found in the server';
        main.appendChild(sub);
        chip.appendChild(main);

        const remove = document.createElement('button');
        remove.type = 'button';
        remove.className = 'chip-remove';
        remove.textContent = '×';
        remove.setAttribute('aria-label', (matched ? matched.name : roleId) + ': remove this role from the list');
        remove.addEventListener('click', () => removeRole(index));
        chip.appendChild(remove);

        container.appendChild(chip);
    });
    updateFilterModeUI(getFilterModeDom());
}

function toggleRole(roleId) {
    const roles = getCurFilter().roles;
    const index = roles.indexOf(roleId);
    if (index > -1) roles.splice(index, 1);
    else roles.push(roleId);
    onConfigModified('role_filters');
    updateModuleBadges();
    updateNavCounts();
    renderRoleChips();
    renderRolePickerList($('role-search-input') ? $('role-search-input').value : '');
}

function removeRole(index) {
    getCurFilter().roles.splice(index, 1);
    onConfigModified('role_filters');
    updateModuleBadges();
    updateNavCounts();
    renderRoleChips();
    renderRolePickerList($('role-search-input') ? $('role-search-input').value : '');
}

/* Role ids are validated with **exactly the server's rule** (`RoleFilterSettings::sanitize`): digits
   only, within `u64` and `> 0`, converted to the canonical decimal form. Otherwise the panel would
   show an invalid id (e.g. 21+ digits or `0`) as a chip that the server silently drops when saving. */
const MAX_ROLE_ID = 18446744073709551615n;
function normalizeRoleId(raw) {
    const text = String(raw === undefined || raw === null ? '' : raw).trim();
    if (!/^\d{1,25}$/.test(text)) return null;
    let value;
    try {
        value = BigInt(text);
    } catch (err) {
        return null;
    }
    if (value <= 0n || value > MAX_ROLE_ID) return null;
    return value.toString();
}

/* Ids typed by hand, separated by commas/spaces; the server's rule applies. */
function addRoleFromInput() {
    const box = $('role-input-box');
    if (!box) return;
    const raw = (box.value || '').trim();
    if (!raw) return;
    const ids = raw.split(/[\s,]+/).map(normalizeRoleId).filter(id => id !== null);
    const filter = getCurFilter();
    let added = 0;
    ids.forEach(id => {
        if (filter.roles.indexOf(id) === -1) {
            filter.roles.push(id);
            added++;
        }
    });
    box.value = '';
    if (!added) {
        showToast('no valid role id to add', true);
        return;
    }
    onConfigModified('role_filters');
    updateModuleBadges();
    updateNavCounts();
    renderRoleChips();
    renderRolePickerList($('role-search-input') ? $('role-search-input').value : '');
}

/* Role picker */
function pickerResults(query) {
    const q = (query || '').toLowerCase().trim();
    return discordRoles.filter(r => !q || r.name.toLowerCase().indexOf(q) > -1 || r.id.indexOf(q) > -1);
}

function pickerMessage(text) {
    const el = document.createElement('p');
    el.className = 'picker-empty';
    el.textContent = text;
    return el;
}

function renderRolePickerList(query) {
    const list = $('role-picker-list');
    if (!list) return;
    list.textContent = '';
    // Clear the cursor left from the previous round: no stale id with an empty result list.
    const search = $('role-search-input');
    if (search) search.removeAttribute('aria-activedescendant');
    const results = pickerResults(query);
    if ($('role-picker-count')) $('role-picker-count').textContent = results.length + '/' + discordRoles.length;

    if (!discordRoles.length) {
        list.appendChild(pickerMessage(rolesLoaded ? 'No roles found for this scope.' : 'Loading server roles…'));
        return;
    }
    if (!results.length) {
        list.appendChild(pickerMessage('No matching role.'));
        return;
    }

    const selected = getCurFilter().roles || [];
    results.forEach((role, index) => {
        const item = document.createElement('div');
        item.className = 'picker-item';
        item.setAttribute('role', 'option');
        // The listbox options are addressed from the keyboard with `aria-activedescendant`: the
        // search field keeps the focus (a single Tab stop) and the arrow keys move the cursor.
        item.id = 'role-option-' + role.id;
        item.setAttribute('aria-selected', selected.indexOf(role.id) > -1 ? 'true' : 'false');
        if (selected.indexOf(role.id) > -1) item.classList.add('is-selected');
        if (index === pickerCursor) item.classList.add('is-cursor');
        item.addEventListener('click', () => toggleRole(role.id));

        const dot = document.createElement('span');
        dot.className = 'role-dot';
        dot.style.setProperty('--role-color', role.color);
        item.appendChild(dot);

        const body = document.createElement('span');
        body.className = 'picker-item-body';
        const name = document.createElement('span');
        name.className = 'picker-item-name';
        name.textContent = '@' + role.name;
        body.appendChild(name);
        const id = document.createElement('span');
        id.className = 'picker-item-id';
        id.textContent = role.id;
        body.appendChild(id);
        // The global scope lists the roles of all servers: name the server so roles with the same
        // name can be told apart.
        if (activeServer === 'global' && role.guild_name) {
            const guild = document.createElement('span');
            guild.className = 'picker-item-guild';
            guild.textContent = role.guild_name;
            body.appendChild(guild);
        }
        item.appendChild(body);

        if (selected.indexOf(role.id) > -1) {
            const check = document.createElement('span');
            check.className = 'picker-check';
            check.textContent = 'selected';
            item.appendChild(check);
        }
        list.appendChild(item);
    });

    syncPickerActiveDescendant();
}

/* `aria-activedescendant` of the search field points at the option chosen with the arrow keys: a screen
   reader announces it without moving the focus. */
function syncPickerActiveDescendant() {
    const search = $('role-search-input');
    const list = $('role-picker-list');
    if (!search || !list) return;
    const active = pickerCursor > -1 ? list.children[pickerCursor] : null;
    if (active && active.id) search.setAttribute('aria-activedescendant', active.id);
    else search.removeAttribute('aria-activedescendant');
}

function openRolePicker() {
    const pop = $('role-picker-dropdown');
    if (!pop) return;
    pop.hidden = false;
    $('btn-toggle-picker').setAttribute('aria-expanded', 'true');
    const search = $('role-search-input');
    if (search) {
        search.value = '';
        pickerCursor = -1;
        search.setAttribute('aria-expanded', 'true');
        renderRolePickerList('');
        search.focus();
    }
}

function closeRolePicker() {
    const pop = $('role-picker-dropdown');
    if (!pop || pop.hidden) return;
    pop.hidden = true;
    $('btn-toggle-picker').setAttribute('aria-expanded', 'false');
    const search = $('role-search-input');
    if (search) search.setAttribute('aria-expanded', 'false');
}

function toggleRolePicker() {
    const pop = $('role-picker-dropdown');
    if (pop && pop.hidden) openRolePicker();
    else closeRolePicker();
}

function movePickerCursor(delta) {
    const results = pickerResults($('role-search-input').value);
    if (!results.length) return;
    pickerCursor = (pickerCursor + delta + results.length) % results.length;
    const list = $('role-picker-list');
    Array.prototype.slice.call(list.children).forEach((el, index) => {
        el.classList.toggle('is-cursor', index === pickerCursor);
    });
    const active = list.children[pickerCursor];
    if (active && active.scrollIntoView) active.scrollIntoView({ block: 'nearest' });
    syncPickerActiveDescendant();
}

function onPickerKeydown(e) {
    if (e.key === 'ArrowDown') { e.preventDefault(); movePickerCursor(1); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); movePickerCursor(-1); }
    else if (e.key === 'Enter') {
        e.preventDefault();
        const results = pickerResults($('role-search-input').value);
        if (pickerCursor > -1 && results[pickerCursor]) toggleRole(results[pickerCursor].id);
        else if (results.length === 1) toggleRole(results[0].id);
    }
}

/* Scope (global / server) */

function updateServerSelectDropdown() {
    const select = $('server-select');
    if (!select) return;
    const previous = activeServer;
    select.textContent = '';

    const globalOption = document.createElement('option');
    globalOption.value = 'global';
    globalOption.textContent = 'Global / default · all servers';
    select.appendChild(globalOption);

    const guilds = rawGuildsList.slice();
    rawChannelsList.forEach(guild => {
        if (!guilds.some(existing => String(existing.guild_id) === String(guild.guild_id))) guilds.push(guild);
    });
    guilds.forEach(guild => {
        const option = document.createElement('option');
        option.value = guild.guild_id;
        option.textContent = guild.guild_name + (isServerCustomized(guild.guild_id) ? ' · custom' : '');
        select.appendChild(option);
    });

    // If the server is no longer listed (e.g. the bot was removed), do not stay in an invisible
    // scope.
    select.value = previous;
    if (select.value !== previous) {
        select.value = 'global';
        activeServer = 'global';
    }
}

function channelsForGuild(guildId) {
    const item = rawChannelsList.filter(guild => String(guild.guild_id) === String(guildId))[0];
    const known = item ? (item.channels || []).map(normalizeChannel) : [];
    const saved = rawGuildPayload[guildId] && rawGuildPayload[guildId].channels || {};
    Object.keys(saved).forEach(id => {
        if (!known.some(channel => channel.id === String(id))) {
            known.push({ id: String(id), name: 'channel ' + id + ' · saved', kind: 'text', parent_id: null, nsfw: false, offline: true });
        }
    });
    return known;
}

function updateChannelSelect() {
    const wrap = $('channel-scope-wrap');
    const select = $('channel-select');
    if (!wrap || !select) return;
    const guildScope = activeServer !== 'global';
    wrap.hidden = !guildScope;
    if (!guildScope) return;
    const previous = activeChannel;
    select.textContent = '';
    const inherit = document.createElement('option');
    inherit.value = '';
    inherit.textContent = 'Whole server (no channel selected)';
    select.appendChild(inherit);
    channelsForGuild(activeServer).forEach(channel => {
        const option = document.createElement('option');
        option.value = channel.id;
        const kind = channel.kind === 'forum' ? 'forum' : (isThreadChannel(channel) ? 'thread' : channel.kind);
        option.textContent = '#' + channel.name + ' · ' + kind + (channel.offline ? ' · offline' : '');
        select.appendChild(option);
    });
    select.value = previous || '';
    if (select.value !== (previous || '')) {
        activeChannel = null;
        select.value = '';
    }
    const status = $('channel-fetch-status');
    if (status) {
        status.textContent = channelFetchError
            ? 'The channel list could not be fetched; saved channels are kept.'
            : (channelsLoaded ? channelsForGuild(activeServer).length + ' channels' : 'Loading channel list…');
        status.dataset.tone = channelFetchError ? 'error' : '';
    }
}

function updateScopeUI() {
    const badge = $('server-custom-badge');
    const button = $('btn-toggle-custom');
    const notice = $('server-inherit-notice');
    const echo = $('scope-echo');
    updateChannelSelect();
    const guild = rawGuildsList.filter(g => g.guild_id === activeServer)[0];
    const pickerLabel = $('picker-scope-label');
    if (pickerLabel) {
        // The global scope lists the roles of **all servers** (with the server name), so the label
        // changes accordingly.
        pickerLabel.textContent = activeServer === 'global' ? 'Pick a role from all servers' : 'Pick a role from the server';
    }

    if (activeServer === 'global') {
        if (badge) { badge.textContent = 'global default'; delete badge.dataset.tone; }
        if (button) button.hidden = true;
        if (notice) notice.hidden = true;
        if (echo) echo.textContent = 'global default · all servers';
        updateBlockBadges();
        return;
    }

    const pinned = overrideOf(activeServer) || {};
    const pinnedCount = BLOCK_KEYS.filter(key => !!pinned[key]).length;
    const channelCount = pinned.channels ? Object.keys(pinned.channels).length : 0;
    const customized = pinnedCount > 0 || channelCount > 0;
    if (badge) {
        badge.textContent = customized ? pinnedCount + '/' + BLOCK_KEYS.length + ' custom sections' + (channelCount ? ' · ' + channelCount + ' channels' : '') : 'inherits';
        badge.dataset.tone = customized ? 'custom' : 'inherit';
    }
    if (button) {
        // Single sections are reset with "reset to global" in their headings; this button appears
        // only for deleting the **whole** server record.
        button.hidden = !customized;
        button.textContent = 'Reset to default';
    }
    if (notice) notice.hidden = customized;
    if (echo) {
        echo.textContent = (guild ? guild.guild_name : 'server ' + activeServer) +
            (activeChannel ? ' · channel #' + activeChannel : (customized ? ' · ' + pinnedCount + '/' + BLOCK_KEYS.length + ' custom sections' : ' · global defaults'));
    }
    updateBlockBadges();
}

/* The "inherited / custom" badge and the "reset to global" button in the section headings. Both are
   hidden in the global scope, where an override makes no sense. */
function updateBlockBadges() {
    const guildScope = activeServer !== 'global';
    qsa('[data-block-badge]').forEach(el => {
        if (!guildScope) {
            el.hidden = true;
            delete el.dataset.tone;
            return;
        }
        const overridden = isBlockOverridden(el.dataset.blockBadge);
        el.hidden = false;
        el.textContent = overridden ? 'custom · ' + (activeChannel ? 'channel' : 'server') : (activeChannel ? inheritanceSource(el.dataset.blockBadge, activeServer, activeChannel) : 'miras');
        el.dataset.tone = overridden ? 'custom' : 'inherit';
    });
    qsa('[data-block-reset]').forEach(el => {
        el.hidden = !(guildScope && isBlockOverridden(el.dataset.blockReset));
        el.textContent = activeChannel ? 'reset to inherited' : 'reset to global';
    });
}

function refreshScope() {
    updateServerSelectDropdown();
    updateScopeUI();
}

function onServerChange() {
    commitDomToActiveConfig();
    const select = $('server-select');
    activeServer = select ? select.value : 'global';
    activeChannel = null;
    refreshScope();
    filterDiscordRolesForActiveServer();
    renderUI();
}

function onChannelChange() {
    commitDomToActiveConfig();
    const select = $('channel-select');
    activeChannel = select && select.value ? String(select.value) : null;
    refreshScope();
    renderUI();
}

function toggleServerCustomSettings() {
    if (activeServer === 'global' || !isServerCustomized(activeServer)) return;
    openModal({
        kicker: 'scope',
        title: 'Reset the server settings',
        body: 'The sections pinned in this server will be deleted and the server will inherit the global defaults. Channel settings are kept. The change becomes permanent when you save.',
        confirmLabel: 'Reset to default',
        onConfirm: () => {
            const old = rawOverrides[activeServer] || {};
            BLOCK_KEYS.forEach(key => delete old[key]);
            if (Object.keys(old).some(key => key === 'channels' || old[key])) rawOverrides[activeServer] = old;
            else delete rawOverrides[activeServer];
            // Channel blocks are kept unchanged when the server blocks are reset.
            if (appSettings.guilds[activeServer]) {
                const fresh = resolveSettings(ensureConfigShape(appSettings), {});
                BLOCK_KEYS.forEach(key => { appSettings.guilds[activeServer][key] = fresh[key]; });
            }
            markDirty();
            refreshScope();
            renderUI();
            showToast('server settings reset to default');
        }
    });
}

/* Network */

/* Fills the version badge from `/api/info`: `v0.2.0` for a release, `v0.2.0+5` (5 commits after the tag)
   or `+dev` for a development build, `*` for a dirty tree. The full details (sha, date, target, tag)
   are in the `title`. */
function updateVersionBadge() {
    const badge = $('app-version');
    if (!badge) return;
    const semver = BOTGEK_INFO.version || '—';
    const commits = BOTGEK_INFO.commits_since_tag;
    const release = !!BOTGEK_INFO.is_release;
    const suffix = release ? '' : (commits ? '+' + commits : '+dev');
    badge.textContent = 'v' + semver + suffix + (BOTGEK_INFO.is_dirty ? '*' : '');
    badge.dataset.tone = release ? 'release' : 'dev';
    badge.title = [
        BOTGEK_INFO.full_version || 'v' + semver,
        release ? 'release' : (BOTGEK_INFO.is_dirty ? 'development · dirty tree' : 'development build'),
        'commit ' + (BOTGEK_INFO.git_sha || 'unknown'),
        BOTGEK_INFO.git_tag
            ? BOTGEK_INFO.git_tag + (commits ? ' +' + commits + ' commit' : ' (exact match)')
            : 'no tag',
        BOTGEK_INFO.build_date || 'unknown date',
        BOTGEK_INFO.target || 'unknown target'
    ].join(' · ');
}

/* Version, actual WebUI port and the fallback domains from .env. */
async function fetchInfo() {
    try {
        const res = await apiFetch('/api/info');
        if (res.ok) BOTGEK_INFO = await res.json();
    } catch (err) {
        console.warn('api/info unreadable', err);
    }

    updateVersionBadge();
    if ($('brand-port') && BOTGEK_INFO.port) $('brand-port').textContent = 'webui · port ' + BOTGEK_INFO.port;
    updatePlatformHosts();
}

async function fetchSettings() {
    try {
        const res = await apiFetch('/api/settings');
        if (!res.ok) throw new Error('HTTP ' + res.status);
        settingsRevision = res.headers.get('ETag');
        appSettings = normalizeFromServer(await res.json());
        savedSnapshot = JSON.stringify(buildPayload());
        dirty = false;
        refreshScope();
        renderUI();
        updateDirtyUI();
    } catch (err) {
        console.error('settings unreadable', err);
        showToast('settings unreadable · ' + err.message, true);
    }
}

async function fetchDiscordRoles() {
    try {
        const res = await apiFetch('/api/discord/roles');
        if (!res.ok) throw new Error('HTTP ' + res.status);
        rawGuildsList = await res.json();
        rolesLoaded = true;
        refreshScope();
        filterDiscordRolesForActiveServer();
    } catch (err) {
        // Do not stay at "Loading…" forever: the picker switches to its empty-list message.
        rolesLoaded = true;
        console.warn('roles unreadable', err);
        showToast('server roles unavailable · role ids can be typed by hand', true);
    }
}

async function fetchDiscordChannels() {
    try {
        const res = await apiFetch('/api/discord/channels');
        if (!res.ok) throw new Error('HTTP ' + res.status);
        const result = await res.json();
        if (!Array.isArray(result)) throw new Error('invalid channel list');
        rawChannelsList = result.map(guild => ({
            guild_id: String(guild.guild_id),
            guild_name: String(guild.guild_name || guild.guild_id),
            channels: Array.isArray(guild.channels) ? guild.channels.map(normalizeChannel).filter(channel => channel.id) : []
        }));
        channelsLoaded = true;
        channelFetchError = false;
        refreshScope();
    } catch (err) {
        // Known saved scopes remain visible and editable after API failure.
        channelFetchError = true;
        updateChannelSelect();
        showToast('channels unavailable · saved channel settings are kept', true);
    }
}

function retryDiscordChannels() {
    fetchDiscordChannels();
}

/* Real availability: the lamp in the header follows the /api/health response. */
async function checkHealth() {
    const led = $('led');
    const status = $('system-status');
    try {
        const res = await apiFetch('/api/ready');
        const readiness = await res.json();
        if (!res.ok) throw new Error(!readiness.discord ? 'Discord connection not ready' : 'Persistent database not ready');
        if (led) led.dataset.state = 'live';
        if (status) status.textContent = 'system live · port ' + (BOTGEK_INFO.port || '—');
        if ($('foot-api')) $('foot-api').textContent = 'api · healthy · port ' + (BOTGEK_INFO.port || '—');
    } catch (err) {
        if (led) led.dataset.state = 'down';
        if (status) status.textContent = err.message || 'the server is not responding';
        if ($('foot-api')) $('foot-api').textContent = 'api · no response';
    }
}

/* Recent events: written with `textContent`, because a log line can contain user content/URLs. */
async function loadLogs() {
    const list = $('logs-list');
    const empty = $('logs-empty');
    if (!list || !empty) return;
    const warnOnly = $('logs-warn-only') && $('logs-warn-only').checked;
    try {
        const res = await apiFetch('/api/logs');
        if (!res.ok) throw new Error(String(res.status));
        const entries = (await res.json()).filter(e => !warnOnly || e.level === 'warn' || e.level === 'error');
        list.replaceChildren(...entries.map(entry => {
            const item = document.createElement('li');
            item.dataset.level = entry.level;
            const time = document.createElement('span');
            time.className = 'log-time';
            time.textContent = new Date(entry.at_ms).toLocaleTimeString('tr-TR');
            const level = document.createElement('span');
            level.className = 'log-level';
            level.textContent = entry.level;
            const message = document.createElement('span');
            const fields = Object.entries(entry.fields || {}).map(([k, v]) => k + '=' + v).join(' ');
            message.textContent = entry.message + (fields ? ' · ' + fields : '');
            item.append(time, level, message);
            return item;
        }));
        empty.textContent = 'no entries';
        empty.hidden = entries.length > 0;
        if ($('nav-count-logs')) $('nav-count-logs').textContent = String(entries.length);
    } catch (err) {
        list.replaceChildren();
        empty.hidden = false;
        empty.textContent = 'logs unavailable';
    }
}

/* The original label of the primary button is captured once, so consecutive saves do not mistake a
   temporary label ("Saving…" / "Saved") for the permanent one. */
let saveButtonLabel = null;
let saveInFlight = false;

function restoreSaveButton(button) {
    if (saveButtonLabel !== null) button.innerHTML = saveButtonLabel;
}

function setSaving(busy) {
    ['btn-save', 'btn-save-dock'].forEach(id => {
        const el = $(id);
        if (el) el.disabled = busy;
    });
    // While saving, the region is marked busy: a screen reader waits and does not retry.
    const region = $('main');
    if (region) {
        if (busy) region.setAttribute('aria-busy', 'true');
        else region.removeAttribute('aria-busy');
    }
    const button = $('btn-save');
    if (!button) return;
    if (saveButtonLabel === null) saveButtonLabel = button.innerHTML;
    if (busy) {
        clearTimeout(saveConfirmTimer);
        delete button.dataset.confirmed;
        button.textContent = 'Saving…';
    } else {
        restoreSaveButton(button);
    }
}

async function saveSettingsToServer() {
    // Ctrl+S bypasses the button: only one save runs at a time.
    if (saveInFlight) return;
    // Until the settings are loaded the model holds defaults: saving would erase the real settings.
    if (!settingsRevision) {
        showToast('not saved · the settings are not loaded yet, reload first', true);
        return;
    }
    saveInFlight = true;
    commitDomToActiveConfig();
    const submitted = JSON.stringify(buildPayload());
    const submittedRevision = typeof editRevision === 'number' ? editRevision : null;
    setSaving(true);
    let saved = false;
    try {
        const res = await apiFetch('/api/settings', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', 'If-Match': settingsRevision },
            body: submitted
        });
        if (res.ok) {
            const result = await res.json();
            settingsRevision = (res.headers && res.headers.get('ETag')) || settingsRevision;
            const editedWhileSaving = submittedRevision !== null && editRevision !== submittedRevision;
            const unchanged = !editedWhileSaving && JSON.stringify(buildPayload()) === submitted;
            if (unchanged && result.settings) {
                appSettings = normalizeFromServer(result.settings);
                renderUI();
            }
            // Server sanitization is accepted only when no local edit happened during
            // the request; otherwise the new local data remains in the working model.
            savedSnapshot = unchanged ? JSON.stringify(buildPayload()) : submitted;
            dirty = JSON.stringify(buildPayload()) !== savedSnapshot;
            saved = true;
            updateDirtyUI();
            refreshScope();
            showToast('settings saved · ' + new Date().toLocaleTimeString());
        } else if (res.status === 412) {
            // Another tab saved in the meantime: this tab's changes were not written over it and
            // stay dirty.
            showToast('not saved · the settings were changed in another tab', true);
            openModal({
                kicker: 'conflict',
                title: 'The settings were changed in another tab',
                body: 'The changes in this tab were not written over those saved in the other tab. You can load the current settings and redo your changes; loading discards the unsaved changes in this tab.',
                confirmLabel: 'Load current settings',
                tone: 'primary',
                onConfirm: reloadSettings
            });
        } else {
            // If the server returned a validation/body error, show its message (e.g. no write
            // permission: "Permission denied").
            let detail = '';
            try {
                const body = await res.json();
                if (body && body.error) detail = ' · ' + body.error;
            } catch (ignored) { /* ignore a body that is not JSON */ }
            showToast('could not save · HTTP ' + res.status + detail, true);
        }
    } catch (err) {
        showToast('could not reach the server · ' + err.message, true);
    } finally {
        saveInFlight = false;
        setSaving(false);
        if (saved) confirmSaveInPlace();
    }
}

/* A successful save is confirmed **in place**: the primary button briefly says "Saved". The toast only
   supports it. */
function confirmSaveInPlace() {
    const button = $('btn-save');
    if (!button) return;
    clearTimeout(saveConfirmTimer);
    button.dataset.confirmed = 'true';
    button.textContent = 'Saved';
    saveConfirmTimer = setTimeout(() => {
        delete button.dataset.confirmed;
        restoreSaveButton(button);
    }, 2400);
}

/* Reloads the settings saved on the server (discarding unsaved changes). */
async function reloadSettings() {
    await fetchSettings();
    showToast('saved settings reloaded');
}

function filterDiscordRolesForActiveServer() {
    discordRoles = [];
    rawGuildsList.forEach(guild => {
        if (activeServer === 'global' || guild.guild_id === activeServer) {
            guild.roles.forEach(role => discordRoles.push(Object.assign({}, role, { guild_name: guild.guild_name })));
        }
    });
    renderRolePickerList($('role-search-input') ? $('role-search-input').value : '');
    renderRoleChips();
}

/* Rendering */

function renderUI() {
    const cfg = getActiveConfig();
    writeModulesDom(cfg.modules);
    writeAiDom(cfg.ai);
    writeEngineDom(getEngineConfig(cfg));

    const filter = cfg.role_filters[currentModule] || { mode: 'disabled', roles: [] };
    qsa('input[name="filter-mode"]').forEach(radio => { radio.checked = radio.value === filter.mode; });
    selectStudioModule(currentModule);

    updateModuleUI();
    updateEngineSummary();
    updateEngineDependencies();
    updateCharCount();
    updatePresetChips();
    updatePlatformHosts();
    updateDirtyUI();
}

/* Confirmation dialog */

/* Focusable elements of the confirmation dialog (for the focus trap). */
function modalFocusables() {
    const card = qs('.modal-card');
    if (!card) return [];
    return Array.prototype.slice.call(
        card.querySelectorAll('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])')
    ).filter(el => !el.disabled && !el.hidden);
}

/* Focus cycles inside the dialog: Tab goes from the last element to the first, Shift+Tab back. */
function trapModalFocus(e) {
    if (e.key !== 'Tab') return;
    const items = modalFocusables();
    if (!items.length) return;
    const first = items[0];
    const last = items[items.length - 1];
    if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
    }
}

function openModal(options) {
    const modal = $('modal');
    if (!modal) return;
    $('modal-kicker').textContent = options.kicker || 'confirm';
    $('modal-title').textContent = options.title || '';
    $('modal-body').textContent = options.body || '';
    const confirm = $('modal-confirm');
    confirm.textContent = options.confirmLabel || 'Confirm';
    confirm.classList.toggle('btn-danger', options.tone !== 'primary');
    modalAction = options.onConfirm || null;
    modalReturnFocus = document.activeElement;
    modal.hidden = false;
    confirm.focus();
}

function closeModal() {
    const modal = $('modal');
    if (modal) modal.hidden = true;
    modalAction = null;
    // Focus returns to the element that opened the dialog, so keyboard users do not get lost.
    if (
        modalReturnFocus &&
        typeof modalReturnFocus.focus === 'function' &&
        document.contains(modalReturnFocus)
    ) {
        modalReturnFocus.focus();
    }
    modalReturnFocus = null;
}

function requestReload(title, body) {
    if (!dirty) {
        reloadSettings();
        return;
    }
    openModal({
        kicker: 'unsaved changes',
        title: title,
        body: body,
        confirmLabel: 'Discard changes',
        onConfirm: reloadSettings
    });
}

/* Toast */

function showToast(message, isError) {
    const toast = $('toast');
    if (!toast) return;
    const life = isError ? 5200 : 3200;
    $('toast-msg').textContent = message;
    if ($('toast-led')) $('toast-led').dataset.state = isError ? 'down' : 'live';
    toast.dataset.tone = isError ? 'error' : 'ok';
    toast.style.setProperty('--toast-life', life + 'ms');
    // Reset the class to restart the animation (reflow first, then add).
    toast.classList.remove('is-open');
    void toast.offsetWidth;
    toast.classList.add('is-open');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => toast.classList.remove('is-open'), life);
}

/* Section highlight by scroll position */

/* Applies the active section mark in one place: visual (`is-active`) + accessible (`aria-current`), so the
   state is not conveyed by color alone. */
function setActiveNav(sectionId) {
    qsa('[data-nav]').forEach(link => {
        const on = link.dataset.nav === sectionId;
        link.classList.toggle('is-active', on);
        if (on) link.setAttribute('aria-current', 'true');
        else link.removeAttribute('aria-current');
    });
}

function initScrollspy() {
    if (!('IntersectionObserver' in window)) return;
    const observer = new IntersectionObserver(entries => {
        entries.forEach(entry => {
            if (!entry.isIntersecting) return;
            setActiveNav(entry.target.id);
        });
    }, { rootMargin: '-40% 0px -55% 0px', threshold: 0 });
    qsa('.sheet').forEach(section => observer.observe(section));
    // Match the initial mark in the HTML at startup.
    const first = qs('[data-nav].is-active');
    if (first) setActiveNav(first.dataset.nav);
}

/* Events */

function bind() {
    // Settings rows: a switch takes its name/description from the texts in its row
    wireSwitchLabels();

    // Module switches
    MODULE_KEYS.forEach(key => {
        const box = $('mod-' + key);
        if (!box) return;
        box.addEventListener('change', () => {
            onConfigModified('modules');
            updateModuleUI();
            updatePlatformHosts();
        });
    });

    // Jump from a module row to its role filter
    qsa('[data-jump-module]').forEach(button => button.addEventListener('click', () => {
        selectStudioModule(button.dataset.jumpModule);
        scrollToSection('sec-role-filters');
        const tab = $('modtab-' + button.dataset.jumpModule);
        if (tab) tab.focus({ preventScroll: true });
    }));

    // AI persona
    if ($('ai-model-box')) $('ai-model-box').addEventListener('input', () => {
        onConfigModified('ai');
        updateNavCounts();
        updatePresetChips();
    });
    if ($('ai-prompt-box')) $('ai-prompt-box').addEventListener('input', () => {
        onConfigModified('ai');
        updateCharCount();
    });
    qsa('[data-model-preset]').forEach(button => button.addEventListener('click', () => setModelPreset(button.dataset.modelPreset)));

    // Motor
    qsa('[data-engine-switch]').forEach(el => el.addEventListener('change', () => {
        onConfigModified('engine');
        updateEngineSummary();
        updateEngineDependencies();
    }));
    qsa('[data-engine-range]').forEach(el => el.addEventListener('input', () => {
        onConfigModified('engine');
        updateEngineSummary();
    }));
    qsa('[data-emoji-key]').forEach(el => el.addEventListener('input', () => onConfigModified('engine')));
    if ($('engine-sensitive-mode')) $('engine-sensitive-mode').addEventListener('change', () => onConfigModified('engine'));
    if ($('engine-translation-target')) $('engine-translation-target').addEventListener('input', () => onConfigModified('engine'));
    if ($('channel-select')) $('channel-select').addEventListener('change', onChannelChange);
    if ($('btn-retry-channels')) $('btn-retry-channels').addEventListener('click', retryDiscordChannels);

    // Role studio: tabs (including arrow key navigation)
    const tablist = qs('.studio-list');
    if (tablist) tablist.addEventListener('keydown', onStudioKeydown);
    qsa('[data-studio-module]').forEach(button => button.addEventListener('click', () => selectStudioModule(button.dataset.studioModule)));

    qsa('input[name="filter-mode"]').forEach(radio => radio.addEventListener('change', () => {
        const filter = getCurFilter();
        filter.mode = radio.value;
        onConfigModified('role_filters');
        updateFilterModeUI(radio.value);
        updateModuleBadges();
        updateNavCounts();
    }));

    if ($('btn-toggle-picker')) $('btn-toggle-picker').addEventListener('click', toggleRolePicker);
    if ($('role-search-input')) {
        $('role-search-input').addEventListener('input', () => {
            pickerCursor = -1;
            renderRolePickerList($('role-search-input').value);
        });
        $('role-search-input').addEventListener('keydown', onPickerKeydown);
    }
    if ($('role-input-box')) $('role-input-box').addEventListener('keydown', e => {
        if (e.key === 'Enter') {
            e.preventDefault();
            addRoleFromInput();
        }
    });
    if ($('btn-add-role')) $('btn-add-role').addEventListener('click', addRoleFromInput);

    // Scope
    if ($('server-select')) $('server-select').addEventListener('change', onServerChange);
    if ($('btn-toggle-custom')) $('btn-toggle-custom').addEventListener('click', toggleServerCustomSettings);

    // "Reset to global" per section (visible only for a pinned section in a server scope)
    qsa('[data-block-reset]').forEach(button => button.addEventListener('click', () => resetBlockToGlobal(button.dataset.blockReset)));

    // Save / reload / discard
    ['btn-save', 'btn-save-dock'].forEach(id => {
        const el = $(id);
        if (el) el.addEventListener('click', saveSettingsToServer);
    });
    if ($('btn-reload')) $('btn-reload').addEventListener('click', () => requestReload(
        'Reload saved settings',
        'The settings saved on the server will be loaded again; all unsaved changes will be lost.'
    ));
    if ($('btn-discard')) $('btn-discard').addEventListener('click', () => requestReload(
        'Discard changes',
        'Unsaved changes will be deleted and the settings saved on the server restored.'
    ));

    // Confirmation dialog: focus trap (Tab cycles inside, Escape closes, focus returns on close)
    if ($('modal')) $('modal').addEventListener('keydown', trapModalFocus);

    // Confirmation dialog
    if ($('modal-confirm')) $('modal-confirm').addEventListener('click', () => {
        const action = modalAction;
        closeModal();
        if (action) action();
    });
    qsa('[data-modal-close]').forEach(el => el.addEventListener('click', closeModal));

    // Dropdown: outside clicks and keyboard
    document.addEventListener('click', onDocumentClick);
    window.addEventListener('keydown', onGlobalKeydown);

    // Warn before leaving the tab with unsaved changes.
    window.addEventListener('beforeunload', e => {
        if (!dirty) return;
        e.preventDefault();
        e.returnValue = '';
    });
}

function onStudioKeydown(e) {
    const buttons = qsa('[data-studio-module]');
    const current = buttons.map(b => b.dataset.studioModule).indexOf(currentModule);
    let next = -1;
    if (e.key === 'ArrowDown' || e.key === 'ArrowRight') next = (current + 1) % buttons.length;
    else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') next = (current - 1 + buttons.length) % buttons.length;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = buttons.length - 1;
    if (next < 0) return;
    e.preventDefault();
    const target = buttons[next];
    selectStudioModule(target.dataset.studioModule);
    target.focus();
}

function onDocumentClick(e) {
    const pop = $('role-picker-dropdown');
    if (!pop || pop.hidden) return;
    const inside = e.target instanceof Element && e.target.closest('.picker');
    if (!inside) closeRolePicker();
}

function onGlobalKeydown(e) {
    if (e.key === 'Escape') {
        if ($('modal') && !$('modal').hidden) {
            closeModal();
            return;
        }
        closeRolePicker();
        return;
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
        e.preventDefault();
        saveSettingsToServer();
    }
}

/* Startup */

async function boot() {
    $('btn-logout').addEventListener('click', async () => {
        if (dirty && !window.confirm('There are unsaved changes. Log out anyway?')) return;
        try {
            const response = await apiFetch('/api/auth/logout', { method: 'POST' });
            if (!response.ok) throw new Error('Could not log out');
            window.location.replace('/login');
        } catch (error) { showToast(error.message, true); }
    });
    bind();
    initScrollspy();
    refreshScope();
    renderUI();
    // Addresses from .env and the version come first: the hints use them.
    await fetchInfo();
    await fetchSettings();
    fetchDiscordRoles();
    fetchDiscordChannels();
    checkHealth();
    loadLogs();
    if ($('logs-refresh')) $('logs-refresh').addEventListener('click', loadLogs);
    if ($('logs-warn-only')) $('logs-warn-only').addEventListener('change', loadLogs);
}

if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
} else {
    boot();
}
