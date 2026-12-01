//! Appearance, theme, favicon, and banner sections of the admin panel.

use super::{AdminPanelViewModel, board_settings_form_id, escape_html};
use crate::models::{BannerAsset, BannerTargetType, Board, BoardBannerMode};
use crate::theme_builder::{
    BUILDER_PRESETS, ThemeBuilderConfig, ThemeDensity, ThemeFontFamily,
    builder_defaults_for_preset, parse_builder_config,
};

/// Renders the general site-identity settings section.
pub(super) fn render_site_settings(view: &AdminPanelViewModel<'_>) -> String {
    let global_favicon_exists = crate::favicon::global_has_custom_favicon();
    let global_favicon_version =
        crate::favicon::favicon_version_for_board(None).unwrap_or_default();
    let global_favicon_preview = if global_favicon_exists {
        format!(
            r#"<img class="favicon-inline-preview" src="/favicon-32x32.png?v={version}" alt="global favicon">"#,
            version = escape_html(&global_favicon_version)
        )
    } else {
        String::new()
    };
    let global_favicon_label = if global_favicon_exists {
        "replace favicon"
    } else {
        "global favicon"
    };
    let global_favicon_button = if global_favicon_exists {
        "replace"
    } else {
        "upload"
    };
    let global_favicon_status = if global_favicon_exists {
        "Custom global favicon is active and stored under rustchan-data/runtime/favicon/."
    } else {
        "No custom global favicon uploaded yet."
    };
    let public_url_help = if view.dashboard.public_url == "not configured" {
        "No public URL is configured. Add public hostnames in Network & Security, then restart RustChan."
    } else {
        "Runtime host trust uses settings.toml public_hosts. Change public hostnames in Network & Security, then restart RustChan."
    };

    let section = render_admin_site_settings_section(
        view.csrf_token,
        view.appearance.site_name,
        view.appearance.site_subtitle,
        view.appearance.homepage_new_thread_badges_enabled,
        view.appearance.homepage_new_reply_badges_enabled,
        view.appearance.thread_new_reply_badges_enabled,
        &render_enabled_theme_options(view),
        view.dashboard.public_url,
        public_url_help,
        &global_favicon_preview,
        global_favicon_label,
        global_favicon_button,
        global_favicon_status,
    );
    let hide = crate::templates::live_hide_nsfw_default();
    format!(
        r#"{section}<section class="admin-section" id="visitor-defaults"><h2>Visitor defaults</h2><p>Active and saved: hide NSFW boards <strong>{hide}</strong>. Source: database; applies live. Visitors with a saved preference keep their choice.</p><form method="POST" action="/admin/appearance/defaults"><input type="hidden" name="_csrf" value="{}"><label for="setting-default_hide_nsfw_boards">Hide NSFW boards by default</label><select name="default_hide_nsfw_boards" id="setting-default_hide_nsfw_boards"><option value="false"{}>Show</option><option value="true"{}>Hide</option></select><button type="submit">Save visitor default</button></form></section>"#,
        escape_html(view.csrf_token),
        if hide { "" } else { " selected" },
        if hide { " selected" } else { "" }
    )
}

/// Renders the complete appearance tab of the admin panel.
pub(super) fn render(view: &AdminPanelViewModel<'_>) -> String {
    let theme_catalog_open_attr = if view.open_section == Some("theme-catalog") {
        " open"
    } else {
        ""
    };
    let banner_settings_open_attr = if matches!(
        view.open_section,
        Some("board-banners" | "global-banners" | "home-banners")
    ) || view
        .open_section
        .is_some_and(|section| section.starts_with("board-appearance-"))
    {
        " open"
    } else {
        ""
    };
    let banner_external_links_enabled_checked = if view.appearance.banner_external_links_enabled {
        " checked"
    } else {
        ""
    };
    let global_banner_upload_form = render_banner_upload_form(
        "/admin/site/banner",
        view.csrf_token,
        None,
        view.boards,
        true,
        "upload global banner",
    );
    let home_banner_upload_form = render_banner_upload_form(
        "/admin/home/banner",
        view.csrf_token,
        None,
        view.boards,
        false,
        "upload home banner",
    );
    let global_banner_rows = render_banner_asset_list(
        view.appearance.global_banners,
        view.csrf_token,
        view.boards,
        true,
        "No global board banners uploaded yet.",
    );
    let home_banner_rows = render_banner_asset_list(
        view.appearance.home_banners,
        view.csrf_token,
        view.boards,
        false,
        "No home page banners uploaded yet.",
    );
    let (builtin_theme_cards, custom_theme_cards) = render_theme_cards(view);
    let custom_theme_cards_or_empty = if custom_theme_cards.is_empty() {
        r#"<div class="theme-empty-state">No custom themes yet. Create one above and it will show up here.</div>"#.to_owned()
    } else {
        custom_theme_cards
    };

    render_admin_appearance_section(
        view.csrf_token,
        view.appearance.banner_rotation_interval_minutes,
        banner_external_links_enabled_checked,
        banner_settings_open_attr,
        &global_banner_upload_form,
        &global_banner_rows,
        &home_banner_upload_form,
        &home_banner_rows,
        &render_board_appearance_cards(view),
        theme_catalog_open_attr,
        &builtin_theme_cards,
        &custom_theme_cards_or_empty,
    )
}

/// Renders selectable options for every enabled theme.
fn render_enabled_theme_options(view: &AdminPanelViewModel<'_>) -> String {
    let mut enabled_theme_options = String::new();
    for theme in view.appearance.themes.iter().filter(|theme| theme.enabled) {
        crate::templates::append_html(
            &mut enabled_theme_options,
            format_args!(
                r#"<option value="{slug}"{selected}>{label}</option>"#,
                slug = escape_html(&theme.slug),
                selected = if theme.slug == view.appearance.default_theme {
                    " selected"
                } else {
                    ""
                },
                label = escape_html(&theme.display_name)
            ),
        );
    }
    enabled_theme_options
}

/// Renders per-board appearance and banner settings cards.
fn render_board_appearance_cards(view: &AdminPanelViewModel<'_>) -> String {
    let mut board_appearance_cards = String::new();
    for board in view.boards {
        let board_assets = view
            .appearance
            .board_banners
            .iter()
            .filter(|asset| {
                asset.scope == crate::models::BannerScope::Board && asset.board_id == Some(board.id)
            })
            .cloned()
            .collect::<Vec<_>>();
        board_appearance_cards.push_str(&render_board_appearance_card(
            board,
            view.boards,
            view.csrf_token,
            view.appearance.themes,
            &board_assets,
            view.open_section,
        ));
    }
    board_appearance_cards
}

/// Renders theme-builder preset options and marks the selected preset.
fn render_preset_options(selected_slug: &str) -> String {
    let mut out = String::new();
    for preset in BUILDER_PRESETS {
        crate::templates::append_html(
            &mut out,
            format_args!(
                r#"<option value="{slug}"{selected}>{label}</option>"#,
                slug = escape_html(preset.slug),
                selected = if preset.slug == selected_slug {
                    " selected"
                } else {
                    ""
                },
                label = escape_html(preset.label),
            ),
        );
    }
    out
}

/// Renders a paired color picker and hexadecimal input.
fn render_color_control(label: &str, name: &str, value: &str, help: &str) -> String {
    format!(
        r##"<div class="theme-builder-color-field">
  <span class="theme-builder-field-label">{label}</span>
  <span class="theme-builder-color-row">
    <input type="color" value="{value}" data-theme-builder-color-for="{name}" aria-label="{label} color picker">
    <label class="theme-builder-hex-field"><span>Hex</span><input type="text" name="{name}" value="{value}" maxlength="7" pattern="#[0-9A-Fa-f]{{6}}" spellcheck="false" data-theme-builder-field="{name}"></label>
  </span>
  <small>{help}</small>
</div>"##,
        label = escape_html(label),
        name = escape_html(name),
        value = escape_html(value),
        help = escape_html(help),
    )
}

/// Renders a labeled group of related theme color controls.
fn render_color_group(title: &str, description: &str, controls: &str) -> String {
    format!(
        r#"<div class="theme-builder-color-group">
  <div class="theme-builder-group-header">
    <h4>{title}</h4>
    <p>{description}</p>
  </div>
  <div class="theme-builder-colors-grid">{controls}</div>
</div>"#,
        title = escape_html(title),
        description = escape_html(description),
        controls = controls,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "the builder controls mirror one cohesive theme-editing form"
)]
/// Renders all guided theme-builder control sections.
fn render_builder_sections(config: &ThemeBuilderConfig) -> String {
    let basics = format!(
        r#"<details class="theme-builder-section" open>
  <summary><span>Basics</span><small>Preset, density, type, and corner shape.</small></summary>
  <div class="theme-builder-section-body board-settings-grid">
    <label>Starting preset
      <select name="base_preset" data-theme-builder-field="base_preset">{preset_options}</select>
      <small>Pick the built-in theme that is closest to what you want, then tune from there.</small>
      <noscript><small>To start from the selected preset, fill in the theme name and slug, then save its defaults. Use the regular save button to keep your manual color edits.</small>
      <button type="submit" name="apply_preset" value="1">Save preset defaults</button></noscript>
    </label>
    <label>Compactness
      <select name="density" data-theme-builder-field="density">
        <option value="cozy"{cozy_selected}>Cozy</option>
        <option value="compact"{compact_selected}>Compact</option>
      </select>
      <small>Compact reduces padding and spacing around posts and cards.</small>
    </label>
    <label>Font family
      <select name="font_family" data-theme-builder-field="font_family">
        <option value="system_sans"{sans_selected}>System Sans</option>
        <option value="system_serif"{serif_selected}>System Serif</option>
        <option value="system_mono"{mono_selected}>System Mono</option>
      </select>
      <small>System fonts only, so saved themes stay lightweight and safe.</small>
    </label>
    <label>Border radius
      <input type="range" name="border_radius_px" min="0" max="24" step="1" value="{radius}" data-theme-builder-field="border_radius_px">
      <span class="theme-builder-range-value" data-theme-builder-range-value="border_radius_px">{radius}px</span>
      <small>Lower values feel sharper. Higher values feel softer.</small>
    </label>
  </div>
</details>"#,
        preset_options = render_preset_options(&config.base_preset),
        cozy_selected = if config.density == ThemeDensity::Cozy {
            " selected"
        } else {
            ""
        },
        compact_selected = if config.density == ThemeDensity::Compact {
            " selected"
        } else {
            ""
        },
        sans_selected = if config.font_family == ThemeFontFamily::Sans {
            " selected"
        } else {
            ""
        },
        serif_selected = if config.font_family == ThemeFontFamily::Serif {
            " selected"
        } else {
            ""
        },
        mono_selected = if config.font_family == ThemeFontFamily::Mono {
            " selected"
        } else {
            ""
        },
        radius = config.border_radius_px,
    );
    let page_colors = format!(
        "{background}{panel}{border}",
        background = render_color_control(
            "Page background",
            "background_color",
            &config.background_color,
            "The main page background behind boards, threads, and admin surfaces.",
        ),
        panel = render_color_control(
            "Panel background",
            "panel_color",
            &config.panel_color,
            "Board cards, admin sections, and larger content boxes.",
        ),
        border = render_color_control(
            "Borders and dividers",
            "border_color",
            &config.border_color,
            "General outlines, dividers, and subtle separation lines.",
        ),
    );
    let text_colors = format!(
        "{text}{muted}{link}{link_hover}{quote}{meta}",
        text = render_color_control(
            "Main text",
            "text_color",
            &config.text_color,
            "Primary readable text.",
        ),
        muted = render_color_control(
            "Secondary text",
            "muted_text_color",
            &config.muted_text_color,
            "Helper text, softer labels, and quiet details.",
        ),
        link = render_color_control(
            "Links",
            "link_color",
            &config.link_color,
            "Normal link color.",
        ),
        link_hover = render_color_control(
            "Links on hover",
            "link_hover_color",
            &config.link_hover_color,
            "Link color while the pointer is over it.",
        ),
        quote = render_color_control(
            "Quoted text",
            "quote_color",
            &config.quote_color,
            "Greentext and quoted lines.",
        ),
        meta = render_color_control(
            "Post details",
            "meta_text_color",
            &config.meta_text_color,
            "Timestamps, post numbers, and secondary post info.",
        ),
    );
    let status_colors = format!(
        "{success}{danger}",
        success = render_color_control(
            "Success status",
            "success_color",
            &config.success_color,
            "Positive notices and success accents.",
        ),
        danger = render_color_control(
            "Warning status",
            "danger_color",
            &config.danger_color,
            "Warnings, validation messages, and error accents.",
        ),
    );
    let colors = format!(
        r#"<details class="theme-builder-section" open>
  <summary><span>Colors</span><small>Core page, text, link, and status colors.</small></summary>
  <div class="theme-builder-section-body theme-builder-group-stack">
    {page_group}{text_group}{status_group}
  </div>
</details>"#,
        page_group = render_color_group(
            "Page and background",
            "The broad surfaces that frame the site.",
            &page_colors,
        ),
        text_group = render_color_group(
            "Text and links",
            "Readable text, links, quotes, and post metadata.",
            &text_colors,
        ),
        status_group = render_color_group(
            "Alerts and status",
            "Feedback colors used by success and validation messages.",
            &status_colors,
        ),
    );
    let post_colors = format!(
        "{card}{op_card}{header_bg}{header_text}{header_border}",
        card = render_color_control(
            "Reply card background",
            "card_color",
            &config.card_color,
            "Regular reply cards and post boxes.",
        ),
        op_card = render_color_control(
            "Thread starter background",
            "op_card_color",
            &config.op_card_color,
            "Original post card background.",
        ),
        header_bg = render_color_control(
            "Site header background",
            "header_background_color",
            &config.header_background_color,
            "Top site bar background.",
        ),
        header_text = render_color_control(
            "Site header text",
            "header_text_color",
            &config.header_text_color,
            "Top site bar links and labels.",
        ),
        header_border = render_color_control(
            "Site header border",
            "header_border_color",
            &config.header_border_color,
            "Top site bar bottom border.",
        ),
    );
    let posts = format!(
        r#"<details class="theme-builder-section">
  <summary><span>Posts/cards</span><small>Cards, replies, thread starters, and the site header.</small></summary>
  <div class="theme-builder-section-body theme-builder-group-stack">
    {post_group}
  </div>
</details>"#,
        post_group = render_color_group(
            "Cards and navigation",
            "Post surfaces plus the header that frames them.",
            &post_colors,
        ),
    );
    let input_colors = format!(
        "{input_bg}{input_text}{input_border}",
        input_bg = render_color_control(
            "Field background",
            "input_background_color",
            &config.input_background_color,
            "Text fields and textarea background.",
        ),
        input_text = render_color_control(
            "Field text",
            "input_text_color",
            &config.input_text_color,
            "Text inside inputs and textareas.",
        ),
        input_border = render_color_control(
            "Field border",
            "input_border_color",
            &config.input_border_color,
            "Outline for form fields.",
        ),
    );
    let button_colors = format!(
        "{button_bg}{button_text}{button_border}{button_hover}",
        button_bg = render_color_control(
            "Button background",
            "button_background_color",
            &config.button_background_color,
            "Default button background.",
        ),
        button_text = render_color_control(
            "Button text",
            "button_text_color",
            &config.button_text_color,
            "Button label color.",
        ),
        button_border = render_color_control(
            "Button border",
            "button_border_color",
            &config.button_border_color,
            "Button outline color.",
        ),
        button_hover = render_color_control(
            "Button hover background",
            "button_hover_color",
            &config.button_hover_color,
            "Button background on hover.",
        ),
    );
    let forms = format!(
        r#"<details class="theme-builder-section">
  <summary><span>Forms/buttons</span><small>Inputs, textareas, and action buttons.</small></summary>
  <div class="theme-builder-section-body theme-builder-group-stack">
    {input_group}{button_group}
  </div>
</details>"#,
        input_group = render_color_group(
            "Form fields",
            "Inputs and textareas used for posting and admin forms.",
            &input_colors,
        ),
        button_group = render_color_group(
            "Buttons",
            "Primary action buttons and their hover state.",
            &button_colors,
        ),
    );
    let advanced = format!(
        r#"<details class="theme-builder-section">
  <summary><span>Advanced/legacy CSS</span><small>Manual CSS for legacy themes or small finishing touches.</small></summary>
  <div class="theme-builder-section-body">
    <div class="theme-builder-warning">Guided builder fields are safer and easier to maintain. Use manual CSS only for legacy/manual themes or small scoped overrides; imports and script-like URLs are rejected.</div>
    <label>Manual CSS overrides
      <textarea name="advanced_css" rows="8" spellcheck="false" data-theme-builder-field="advanced_css">{advanced_css}</textarea>
      <small>Optional. Keep overrides scoped to this theme so they do not leak into built-in themes.</small>
    </label>
  </div>
</details>"#,
        advanced_css = escape_html(&config.advanced_css),
    );

    format!("{basics}{colors}{posts}{forms}{advanced}")
}

/// Renders a representative live preview for a guided theme.
fn render_builder_preview(config: &ThemeBuilderConfig, slug: &str) -> String {
    let mut preview_style = format!(
        "color-scheme:{};",
        crate::theme_builder::input_color_scheme(&config.input_background_color)
    );
    for (property, value) in [
        ("bg", &config.background_color),
        ("panel", &config.panel_color),
        ("card", &config.card_color),
        ("op", &config.op_card_color),
        ("text", &config.text_color),
        ("muted", &config.muted_text_color),
        ("link", &config.link_color),
        ("link-hover", &config.link_hover_color),
        ("border", &config.border_color),
        ("input-bg", &config.input_background_color),
        ("input-text", &config.input_text_color),
        ("input-border", &config.input_border_color),
        ("button-bg", &config.button_background_color),
        ("button-text", &config.button_text_color),
        ("button-border", &config.button_border_color),
        ("button-hover", &config.button_hover_color),
        ("header-bg", &config.header_background_color),
        ("header-text", &config.header_text_color),
        ("header-border", &config.header_border_color),
        ("quote", &config.quote_color),
        ("meta", &config.meta_text_color),
        ("success", &config.success_color),
        ("danger", &config.danger_color),
    ] {
        crate::templates::append_html(
            &mut preview_style,
            format_args!("--theme-preview-{property}:{value};"),
        );
    }
    let (gap, padding) = match config.density {
        ThemeDensity::Compact => ("0.35rem", "0.45rem"),
        ThemeDensity::Cozy => ("0.55rem", "0.75rem"),
    };
    crate::templates::append_html(
        &mut preview_style,
        format_args!(
            "--theme-preview-radius:{}px;--theme-preview-font:{};--theme-preview-gap:{gap};--theme-preview-pad:{padding};",
            config.border_radius_px,
            config.font_family.css_stack(),
        ),
    );
    format!(
        r##"<section class="theme-builder-preview-card">
  <div class="admin-card-header">
    <h4>Theme preview</h4>
    <p>Representative RustChan surfaces update when JavaScript is available. Saving still posts the form normally.</p>
  </div>
  <style data-theme-preview-style></style>
  <div class="theme-preview-shell" style="{preview_style}" data-theme-preview data-theme-preview-slug="{slug}" data-theme-preview-preset="{preset}">
    <div class="theme-preview-header">
      <span class="theme-preview-title">RustChan</span>
      <nav class="theme-preview-nav"><a href="#">/tech/</a> <a href="#">/art/</a> <a href="#">/mu/</a></nav>
    </div>
    <div class="theme-preview-panels">
      <article class="theme-preview-panel">
        <div class="theme-preview-card-title">/tech/</div>
        <p class="theme-preview-muted">Board subtitle and home card summary.</p>
        <a href="#">open board</a>
      </article>
      <article class="theme-preview-post theme-preview-op">
        <div class="theme-preview-meta">OP 04/29/2026 No.101 <a href="#">>>102</a></div>
        <p><span class="theme-preview-quote">&gt; quoted line</span><br>Thread starter content with a <a href="#">link</a>.</p>
      </article>
      <article class="theme-preview-post">
        <div class="theme-preview-meta">Reply No.102 <a href="#">>>101</a></div>
        <p>Reply card with metadata, quotelinks, and regular body text.</p>
      </article>
      <div class="theme-preview-form">
        <input type="text" value="Name" aria-label="Preview name">
        <textarea rows="3" aria-label="Preview body">Body text</textarea>
        <div class="theme-preview-actions">
          <button type="button">Post</button>
          <button type="button" class="theme-preview-secondary">Preview</button>
        </div>
      </div>
      <div class="theme-preview-flashes">
        <div class="admin-flash flash-ok">Saved theme preview</div>
        <div class="admin-flash flash-error">Validation message preview</div>
      </div>
    </div>
  </div>
</section>"##,
        slug = escape_html(slug),
        preset = escape_html(&config.base_preset),
        preview_style = escape_html(&preview_style),
    )
}

/// Renders the guided editor for a theme-builder configuration.
fn render_builder_editor(theme_slug: &str, config: &ThemeBuilderConfig) -> String {
    format!(
        r#"<input type="hidden" name="theme_mode" value="builder">
<div class="theme-builder-shell" data-theme-builder>
  <div class="theme-builder-controls">
    {sections}
  </div>
  {preview}
</div>"#,
        sections = render_builder_sections(config),
        preview = render_builder_preview(config, theme_slug),
    )
}

/// Renders the raw CSS editor retained for legacy themes.
fn render_legacy_editor(theme_slug: &str, custom_css: &str) -> String {
    format!(
        r#"<input type="hidden" name="theme_mode" value="legacy">
<div class="theme-editor-built-in-note">
  <p>This is a legacy custom CSS theme. RustChan will keep loading it as-is for compatibility. Guided builder themes are safer and easier to maintain; this editor is for legacy/manual CSS only.</p>
</div>
<div class="theme-editor-css-panel">
  <div class="theme-editor-panel-header">
    <h4>Advanced/legacy CSS</h4>
    <p>Scope everything to <code>html[data-theme="{slug}"]</code>. This is the advanced escape hatch.</p>
  </div>
  <textarea name="custom_css" rows="18" spellcheck="false">{custom_css}</textarea>
  <p class="theme-editor-code-note">Legacy themes continue to work without migration. New guided themes use the builder above instead of requiring raw CSS.</p>
</div>"#,
        slug = escape_html(theme_slug),
        custom_css = escape_html(custom_css),
    )
}

/// Renders editable or read-only metadata fields for a theme.
fn render_theme_metadata_fields(theme: &crate::models::Theme) -> String {
    if theme.is_builtin {
        format!(
            r#"<div class="board-settings-grid">
        <label>Display name<input type="text" value="{name}" maxlength="64" readonly aria-readonly="true"></label>
        <label>Slug<input type="text" value="{slug}" maxlength="32" readonly aria-readonly="true"></label>
        <label>Swatch<input type="color" value="{swatch}" disabled></label>
      </div>
      <div class="board-settings-grid" style="margin-top:0.65rem">
        <label>Description<input type="text" value="{description}" maxlength="256" readonly aria-readonly="true"></label>
      </div>
      <p class="admin-meta-note">Built-in theme metadata is managed by RustChan and cannot be edited here. Only picker visibility can be changed.</p>"#,
            name = escape_html(&theme.display_name),
            slug = escape_html(&theme.slug),
            swatch = escape_html(&theme.swatch_hex),
            description = escape_html(&theme.description),
        )
    } else {
        format!(
            r#"<div class="board-settings-grid">
        <label>Display name<input type="text" name="display_name" value="{name}" maxlength="64" required></label>
        <label>Slug<input type="text" name="slug" value="{slug}" maxlength="32"></label>
        <label>Theme picker swatch<input type="color" name="swatch_hex" value="{swatch}"></label>
      </div>
      <div class="board-settings-grid" style="margin-top:0.65rem">
        <label>Description<input type="text" name="description" value="{description}" maxlength="256"></label>
      </div>"#,
            name = escape_html(&theme.display_name),
            slug = escape_html(&theme.slug),
            swatch = escape_html(&theme.swatch_hex),
            description = escape_html(&theme.description),
        )
    }
}

/// Renders built-in and custom theme cards as separate HTML groups.
fn render_theme_cards(view: &AdminPanelViewModel<'_>) -> (String, String) {
    let mut builtin_theme_cards = String::new();
    let mut custom_theme_cards = String::new();
    for theme in view.appearance.themes {
        let theme_editor = if theme.is_builtin {
            r#"<div class="theme-editor-built-in-note">
<p>Built-in themes are maintained in <code>static/style.css</code>. You can toggle them here for the picker, but guided editing is reserved for custom themes so the shipped presets stay stable.</p>
</div>"#.to_owned()
        } else if let Some(builder_config) = parse_builder_config(&theme.custom_css) {
            render_builder_editor(&theme.slug, &builder_config)
        } else {
            render_legacy_editor(&theme.slug, &theme.custom_css)
        };
        let card_markup = format!(
            r#"<details class="board-settings-card theme-editor-card" id="theme-{slug}">
<summary class="theme-card-summary">
  <span class="theme-card-swatch" style="--theme-swatch:{swatch}"></span>
  <span class="theme-card-heading">
    <strong>{name}</strong>
    <span class="theme-card-meta"><code>{slug}</code>{builtin_tag}{disabled_tag}</span>
  </span>
  <span class="theme-card-description">{description}</span>
</summary>
<form method="POST" action="/admin/theme/update" class="board-settings-form theme-editor-form">
  <input type="hidden" name="_csrf" value="{csrf}">
  <input type="hidden" name="existing_slug" value="{slug}">
  <div class="theme-editor-layout">
    <div class="theme-editor-basics">
      {metadata_fields}
      <div class="board-settings-checks">
        <label><input type="checkbox" name="enabled" value="1"{enabled_ck}> Enabled in theme picker</label>
      </div>
      {theme_editor}
    </div>
  </div>
  <div class="board-settings-actions">
    <button type="submit">save theme settings</button>
  </div>
</form>
{delete_form}
</details>"#,
            csrf = escape_html(view.csrf_token),
            name = escape_html(&theme.display_name),
            slug = escape_html(&theme.slug),
            swatch = escape_html(&theme.swatch_hex),
            builtin_tag = if theme.is_builtin {
                r#" <span class="tag">built-in</span>"#
            } else {
                r#" <span class="tag">custom</span>"#
            },
            disabled_tag = if theme.enabled {
                ""
            } else {
                r#" <span class="tag locked">disabled</span>"#
            },
            description = if theme.description.trim().is_empty() {
                "No description yet.".to_owned()
            } else {
                escape_html(&theme.description)
            },
            enabled_ck = if theme.enabled { " checked" } else { "" },
            metadata_fields = render_theme_metadata_fields(theme),
            theme_editor = theme_editor,
            delete_form = if theme.is_builtin {
                String::new()
            } else {
                format!(
                    r#"<form method="POST" action="/admin/theme/delete" class="theme-editor-delete">
  <input type="hidden" name="_csrf" value="{csrf}">
  <input type="hidden" name="slug" value="{slug}">
  <button type="submit" class="btn-danger" data-confirm="Delete custom theme {slug}?">delete theme</button>
</form>"#,
                    csrf = escape_html(view.csrf_token),
                    slug = escape_html(&theme.slug)
                )
            }
        );
        if theme.is_builtin {
            builtin_theme_cards.push_str(&card_markup);
        } else {
            custom_theme_cards.push_str(&card_markup);
        }
    }
    (builtin_theme_cards, custom_theme_cards)
}

/// Renders a button for copying the configured public URL.
fn render_public_url_copy_button(public_url: &str) -> String {
    if public_url == "not configured" {
        String::new()
    } else {
        format!(
            r#"<button type="button" class="admin-copy-button" data-admin-copy-text="{public_url}" hidden>Copy</button>"#,
            public_url = escape_html(public_url),
        )
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the section interpolates independent pre-rendered controls into fixed HTML"
)]
/// Renders the site identity and favicon settings section.
fn render_admin_site_settings_section(
    csrf_token: &str,
    site_name_val: &str,
    site_subtitle_val: &str,
    homepage_new_thread_badges_enabled: bool,
    homepage_new_reply_badges_enabled: bool,
    thread_new_reply_badges_enabled: bool,
    enabled_theme_options: &str,
    public_url: &str,
    public_url_help: &str,
    global_favicon_preview: &str,
    global_favicon_label: &str,
    global_favicon_button: &str,
    global_favicon_status: &str,
) -> String {
    let public_url_copy_button = render_public_url_copy_button(public_url);
    format!(
        r#"<div class="admin-panel-site-settings" id="site-settings-panel">
<section class="admin-section" id="site-settings">
<h2>// site settings</h2>
<form method="POST" action="/admin/site/settings" class="admin-site-settings-form">
<input type="hidden" name="_csrf" value="{csrf}">
<div class="board-settings-grid admin-settings-grid">
  <label>Site name
    <input type="text" name="site_name" value="{site_name_val}" maxlength="64" placeholder="RustChan"
           style="font-family:inherit">
  </label>
  <label>Home page subtitle
    <input type="text" name="site_subtitle" value="{site_subtitle_val}" maxlength="128" placeholder="select board to proceed"
           style="font-family:inherit">
  </label>
  <label>Default theme
    <select name="default_theme" style="font-family:inherit;padding:0.25rem 0.4rem;background:var(--bg-input);color:var(--text)">
      {enabled_theme_options}
    </select>
  </label>
</div>
<div class="board-settings-checks">
  <label class="admin-inline-checkbox">
    <input type="checkbox" name="homepage_new_thread_badges_enabled" value="1"{homepage_new_thread_badges_enabled_checked}>
    Homepage board-card new-thread badges
  </label>
  <label class="admin-inline-checkbox">
    <input type="checkbox" name="homepage_new_reply_badges_enabled" value="1"{homepage_new_reply_badges_enabled_checked}>
    Show new reply badges on homepage
  </label>
  <label class="admin-inline-checkbox">
    <input type="checkbox" name="thread_new_reply_badges_enabled" value="1"{thread_new_reply_badges_enabled_checked}>
    Board/catalog thread-card new-reply badges
  </label>
</div>
<p class="admin-meta-note admin-meta-note-spaced">
  Track newly created threads on the home page, new replies on the home page, and new replies inside board index/catalog cards independently.
</p>
<div class="board-settings-actions">
  <button type="submit">save settings</button>
</div>
</form>
<div class="admin-subsection admin-subsection-tight" id="public-url-settings">
  <div class="admin-card-header">
    <h3>// public URL</h3>
    <p>Current configured public entry point.</p>
  </div>
  <p class="admin-copy admin-copy-action-row"><strong>{public_url}</strong>{public_url_copy_button}</p>
  <p class="admin-meta-note">{public_url_help}</p>
</div>
<div class="favicon-inline-row favicon-inline-row-global">
{global_favicon_preview}
<form method="POST" action="/admin/site/favicon" enctype="multipart/form-data" class="favicon-inline-form">
<input type="hidden" name="_csrf" value="{csrf}">
<label class="favicon-inline-label">
  {global_favicon_label}
  <input type="file" name="favicon" accept="image/png,image/jpeg,image/webp" required class="favicon-inline-input">
</label>
<button type="submit">{global_favicon_button}</button>
</form>
</div>
<p class="admin-meta-note admin-meta-note-spaced">
  {global_favicon_status}
</p>
</section>
</div>"#,
        csrf = escape_html(csrf_token),
        site_name_val = escape_html(site_name_val),
        site_subtitle_val = escape_html(site_subtitle_val),
        homepage_new_thread_badges_enabled_checked = if homepage_new_thread_badges_enabled {
            " checked"
        } else {
            ""
        },
        homepage_new_reply_badges_enabled_checked = if homepage_new_reply_badges_enabled {
            " checked"
        } else {
            ""
        },
        thread_new_reply_badges_enabled_checked = if thread_new_reply_badges_enabled {
            " checked"
        } else {
            ""
        },
        enabled_theme_options = enabled_theme_options,
        public_url = escape_html(public_url),
        public_url_help = escape_html(public_url_help),
        public_url_copy_button = public_url_copy_button,
        global_favicon_preview = global_favicon_preview,
        global_favicon_label = global_favicon_label,
        global_favicon_button = global_favicon_button,
        global_favicon_status = global_favicon_status,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "the appearance section is one stable server-rendered HTML fragment"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the section interpolates independent pre-rendered appearance controls"
)]
/// Renders the banner and theme-management sections.
fn render_admin_appearance_section(
    csrf_token: &str,
    banner_rotation_interval_minutes: i64,
    banner_external_links_enabled_checked: &str,
    banner_settings_open_attr: &str,
    global_banner_upload_form: &str,
    global_banner_rows: &str,
    home_banner_upload_form: &str,
    home_banner_rows: &str,
    board_appearance_cards: &str,
    theme_catalog_open_attr: &str,
    builtin_theme_cards: &str,
    custom_theme_cards_or_empty: &str,
) -> String {
    let starter_builder = builder_defaults_for_preset("forest");
    format!(
        r##"<div class="admin-panel-appearance" id="appearance">
<section class="admin-section admin-section-collapsible" id="board-banners">
<details class="admin-dropdown" data-admin-dropdown-key="board-banners"{banner_settings_open_attr}>
<summary>// board banners &amp; favicons</summary>
<div class="admin-dropdown-content">
<div class="admin-subsection admin-subsection-tight">
  <div class="admin-card-header">
    <h3>// global board banner settings</h3>
    <p>Control rotation timing and whether banner clicks are allowed to leave the site.</p>
  </div>
  <form method="POST" action="/admin/site/settings" class="admin-site-settings-form admin-banner-settings-form">
    <input type="hidden" name="_csrf" value="{csrf}">
    <div class="board-settings-grid admin-settings-grid">
      <label class="board-settings-field-compact" title="0 means pick a new banner on each refresh. Values above 0 enforce timed rotation.">Rotate banners every (minutes)
        <input type="number" name="banner_rotation_interval_minutes" value="{banner_rotation_interval_minutes}" min="0" max="43200"
               style="font-family:inherit">
      </label>
      <label class="admin-inline-checkbox admin-banner-settings-toggle">
        <input type="checkbox" name="banner_external_links_enabled" value="1"{banner_external_links_enabled_checked} data-banner-external-toggle>
        Allow banners to open external websites after showing the warning page
      </label>
    </div>
    <div class="board-settings-actions">
      <button type="submit">save banner settings</button>
    </div>
  </form>
</div>

<div class="admin-subsection admin-subsection-tight" id="global-banners">
  <div class="admin-card-header">
    <h3>// global board banners</h3>
    <p>These banners rotate on board index and catalog pages unless a board uses its own banner set.</p>
  </div>
  <p class="admin-meta-note">Exact 468x60 aspect ratio required. Minimum 468x60, recommended 936x120. Uploads are converted to WebP.</p>
  {global_banner_upload_form}
  <div class="admin-banner-list">{global_banner_rows}</div>
</div>

<div class="admin-subsection admin-subsection-tight" id="home-banners">
  <div class="admin-card-header">
    <h3>// home page banner settings</h3>
    <p>Use this separate banner area for MOTD, news, or maintenance notices on the home page only.</p>
  </div>
  <p class="admin-meta-note">Exact 468x60 aspect ratio required. Minimum 468x60, recommended 936x120. Uploads are converted to WebP.</p>
  {home_banner_upload_form}
  <div class="admin-banner-list">{home_banner_rows}</div>
</div>

<div class="admin-subsection">
  <div class="admin-card-header">
    <h3>// board appearance overrides</h3>
    <p>Board-specific themes, favicon overrides, and board banner sets are managed here instead of inside the routine board cards.</p>
  </div>
  <div class="admin-board-cards">{board_appearance_cards}</div>
</div>
</div>
</details>
</section>

<section class="admin-section admin-section-collapsible" id="theme-catalog">
<details class="admin-dropdown" data-admin-dropdown-key="theme-catalog"{theme_catalog_open_attr}>
<summary><span>// themes</span></summary>
<div class="admin-dropdown-content">
<details class="admin-dropdown theme-workbench-dropdown" data-admin-dropdown-key="theme-workbench">
<summary><span>// custom theme workshop</span></summary>
<div class="admin-dropdown-content">
<div class="theme-manager-shell">
  <section class="theme-guide-card">
    <div class="admin-card-header">
      <h3>// guided theme builder</h3>
      <p>Build a custom theme with friendly controls, paired hex fields, and a representative preview. RustChan still saves the result as regular server-rendered CSS.</p>
    </div>
    <div class="theme-guide-grid">
      <div class="theme-guide-block">
        <h4>Builder flow</h4>
        <p>Start with a preset, tune the grouped controls, then save a custom theme.</p>
      </div>
      <div class="theme-guide-block">
        <h4>Compatibility</h4>
        <p>Built-in themes stay untouched, and older raw-CSS themes remain editable in legacy mode.</p>
      </div>
    </div>
    <p class="theme-guide-note">Manual CSS is clearly separated in Advanced/legacy CSS so the primary builder stays easy to scan.</p>
  </section>

  <section class="theme-create-card">
    <div class="admin-card-header">
      <h3>// create custom theme</h3>
      <p>Start from a preset, tweak the friendly fields, and RustChan will generate the scoped theme CSS internally.</p>
    </div>
    <form method="POST" action="/admin/theme/create" class="theme-create-form">
      <input type="hidden" name="_csrf" value="{csrf}">
      <div class="board-settings-grid">
        <label>Display name<input type="text" name="display_name" maxlength="64" required></label>
        <label>Slug<input type="text" name="slug" maxlength="32" required placeholder="mytheme"></label>
        <label>Theme picker swatch<input type="color" name="swatch_hex" value="#7ab84e"></label>
      </div>
      <div class="board-settings-grid" style="margin-top:0.65rem">
        <label>Description<input type="text" name="description" maxlength="256" placeholder="What makes this theme distinct?"></label>
      </div>
      <div class="board-settings-checks">
        <label><input type="checkbox" name="enabled" value="1" checked> Shown in theme picker</label>
      </div>
      {starter_builder_form}
      <div class="board-settings-actions">
        <button type="submit">create theme</button>
      </div>
    </form>
  </section>
</div>
</div>
</details>

<section class="theme-manager-group">
  <div class="theme-manager-group-header">
    <h3>// built-in themes</h3>
    <p>Toggle which shipped themes appear in the picker.</p>
  </div>
  <div class="theme-card-grid">{builtin_theme_cards}</div>
</section>

<section class="theme-manager-group">
  <div class="theme-manager-group-header">
    <h3>// custom themes</h3>
    <p>Guided themes reopen in the builder. Older themes without builder metadata stay available as legacy advanced CSS themes.</p>
  </div>
  <div class="theme-card-grid">{custom_theme_cards_or_empty}</div>
</section>
</div>
</details>
</section>
</div>"##,
        csrf = escape_html(csrf_token),
        banner_rotation_interval_minutes = banner_rotation_interval_minutes,
        banner_external_links_enabled_checked = banner_external_links_enabled_checked,
        banner_settings_open_attr = banner_settings_open_attr,
        global_banner_upload_form = global_banner_upload_form,
        global_banner_rows = global_banner_rows,
        home_banner_upload_form = home_banner_upload_form,
        home_banner_rows = home_banner_rows,
        board_appearance_cards = board_appearance_cards,
        theme_catalog_open_attr = theme_catalog_open_attr,
        builtin_theme_cards = builtin_theme_cards,
        custom_theme_cards_or_empty = custom_theme_cards_or_empty,
        starter_builder_form = render_builder_editor("new-theme-preview", &starter_builder),
    )
}

/// Renders banner target-type options and marks the selected value.
fn banner_target_type_options(selected: BannerTargetType) -> String {
    let options = [
        (BannerTargetType::None, "No link"),
        (BannerTargetType::InternalBoard, "Open another board"),
        (BannerTargetType::InternalPath, "Open a specific thread"),
        (BannerTargetType::ExternalUrl, "Open another website"),
    ];
    let mut out = String::new();
    for (value, label) in options {
        crate::templates::append_html(
            &mut out,
            format_args!(
                r#"<option value="{value}"{selected}>{label}</option>"#,
                value = value.as_str(),
                selected = if value == selected { " selected" } else { "" },
                label = label,
            ),
        );
    }
    out
}

/// Renders a normalized banner image preview.
fn banner_preview_html(asset: &BannerAsset, alt: &str) -> String {
    format!(
        r#"<img class="board-banner-preview-image" src="{src}" alt="{alt}" width="{width}" height="{height}">"#,
        src = escape_html(&crate::banner::banner_asset_url(asset)),
        alt = escape_html(alt),
        width = crate::banner::DISPLAY_WIDTH,
        height = crate::banner::DISPLAY_HEIGHT,
    )
}

/// Renders board target options, retaining a missing saved target for repair.
fn banner_board_options(boards: &[Board], selected_value: &str) -> String {
    let trimmed_selected = selected_value.trim().trim_matches('/');
    let mut out = String::new();
    crate::templates::append_html(
        &mut out,
        format_args!(
            r#"<option value=""{}>Choose a board</option>"#,
            if trimmed_selected.is_empty() {
                " selected"
            } else {
                ""
            }
        ),
    );
    let board_exists = boards
        .iter()
        .any(|board| board.short_name == trimmed_selected);
    if !trimmed_selected.is_empty() && !board_exists {
        crate::templates::append_html(
            &mut out,
            format_args!(
                r#"<option value="{value}" selected>Missing board (/{value}/)</option>"#,
                value = escape_html(trimmed_selected),
            ),
        );
    }
    for board in boards {
        crate::templates::append_html(
            &mut out,
            format_args!(
                r#"<option value="{short}"{selected}>/{short}/ — {name}</option>"#,
                short = escape_html(&board.short_name),
                selected = if board.short_name == trimmed_selected {
                    " selected"
                } else {
                    ""
                },
                name = escape_html(&board.name),
            ),
        );
    }
    out
}

/// Renders the target controls for one banner editor.
fn render_banner_target_picker(
    boards: &[Board],
    selected: BannerTargetType,
    target_value: &str,
) -> String {
    let draft = crate::banner::banner_target_draft(selected, target_value);
    format!(
        r#"<div class="admin-banner-target-picker" data-banner-target-picker>
  <label class="admin-banner-field admin-banner-field-wide admin-banner-field-select">When someone clicks the banner
    <select name="target_type" data-banner-target-select>{target_options}</select>
  </label>
  <label class="admin-banner-field admin-banner-target-field" data-banner-target-field="internal_board">Open board
    <select name="target_board_value" data-banner-target-input="internal_board">{board_options}</select>
  </label>
  <label class="admin-banner-field admin-banner-target-field" data-banner-target-field="internal_path">Open specific thread
    <input type="text" name="target_thread_value" value="{thread_value}" maxlength="512" placeholder="/tech/thread/123">
  </label>
  <label class="admin-banner-field admin-banner-target-field" data-banner-target-field="external_url">Open website
    <input type="url" name="target_external_url" value="{external_url}" maxlength="512" placeholder="https://example.com">
  </label>
</div>"#,
        target_options = banner_target_type_options(selected),
        board_options = banner_board_options(boards, &draft.board_value),
        thread_value = escape_html(&draft.thread_value),
        external_url = escape_html(&draft.external_url),
    )
}

/// Renders a banner upload form for the requested scope.
fn render_banner_upload_form(
    action: &str,
    csrf_token: &str,
    board_id: Option<i64>,
    boards: &[Board],
    show_placements: bool,
    button_label: &str,
) -> String {
    let placement_controls = if show_placements {
        r#"<div class="admin-banner-toggle-group">
  <label class="admin-inline-checkbox"><input type="checkbox" name="enabled" value="1" checked> Enabled</label>
  <label class="admin-inline-checkbox"><input type="checkbox" name="show_on_index" value="1" checked> Show on board index</label>
  <label class="admin-inline-checkbox"><input type="checkbox" name="show_on_catalog" value="1" checked> Show on catalog</label>
</div>"#.to_owned()
    } else {
        r#"<div class="admin-banner-toggle-group">
  <label class="admin-inline-checkbox"><input type="checkbox" name="enabled" value="1" checked> Enabled</label>
</div>"#.to_owned()
    };
    format!(
        r#"<form method="POST" action="{action}" enctype="multipart/form-data" class="admin-banner-upload-form admin-banner-editor" data-banner-editor="1">
  <input type="hidden" name="_csrf" value="{csrf}">
  {board_id_input}
  {target_picker}
  {placement_controls}
  <label class="admin-file-field admin-banner-field-wide admin-banner-file-field">Banner image
    <input type="file" name="banner" accept="image/png,image/jpeg,image/gif,image/webp" required class="admin-file-input">
  </label>
  <div class="admin-banner-form-actions">
    <button type="submit">{button_label}</button>
  </div>
  <div class="admin-flash flash-error admin-banner-inline-warning" data-banner-warning hidden></div>
</form>"#,
        action = action,
        csrf = escape_html(csrf_token),
        board_id_input = board_id.map_or_else(String::new, |id| {
            format!(r#"<input type="hidden" name="board_id" value="{id}">"#)
        }),
        target_picker = render_banner_target_picker(boards, BannerTargetType::None, ""),
        placement_controls = placement_controls,
        button_label = escape_html(button_label),
    )
}

/// Renders one saved banner and its update, ordering, and delete controls.
fn render_banner_asset_row(
    asset: &BannerAsset,
    csrf_token: &str,
    boards: &[Board],
    show_placements: bool,
) -> String {
    let placement_controls = if show_placements {
        format!(
            r#"<label class="admin-inline-checkbox"><input type="checkbox" name="show_on_index" value="1"{}> Show on board index</label>
<label class="admin-inline-checkbox"><input type="checkbox" name="show_on_catalog" value="1"{}> Show on catalog</label>"#,
            if asset.show_on_index { " checked" } else { "" },
            if asset.show_on_catalog {
                " checked"
            } else {
                ""
            },
        )
    } else {
        String::new()
    };
    let move_controls = format!(
        r#"<form method="POST" action="/admin/banner/move" class="admin-inline-actions">
  <input type="hidden" name="_csrf" value="{csrf}">
  <input type="hidden" name="banner_id" value="{id}">
  <input type="hidden" name="direction" value="up">
  <button type="submit">up</button>
</form>
<form method="POST" action="/admin/banner/move" class="admin-inline-actions">
  <input type="hidden" name="_csrf" value="{csrf}">
  <input type="hidden" name="banner_id" value="{id}">
  <input type="hidden" name="direction" value="down">
  <button type="submit">down</button>
</form>"#,
        csrf = escape_html(csrf_token),
        id = asset.id,
    );
    format!(
        r#"<div class="admin-banner-row">
  <div class="admin-banner-thumb">{preview}</div>
  <form method="POST" action="/admin/banner/update" class="admin-banner-meta-form admin-banner-editor" data-banner-editor="1">
    <input type="hidden" name="_csrf" value="{csrf}">
    <input type="hidden" name="banner_id" value="{id}">
    {target_picker}
    <div class="admin-banner-toggle-group">
      <label class="admin-inline-checkbox"><input type="checkbox" name="enabled" value="1"{enabled}> Enabled</label>
      {placement_controls}
    </div>
    <div class="admin-banner-form-actions">
      <button type="submit">save banner</button>
    </div>
    <div class="admin-flash flash-error admin-banner-inline-warning" data-banner-warning hidden></div>
  </form>
  <div class="admin-inline-actions admin-inline-actions-spaced">
    {move_controls}
    <form method="POST" action="/admin/banner/delete" class="admin-inline-actions">
      <input type="hidden" name="_csrf" value="{csrf}">
      <input type="hidden" name="banner_id" value="{id}">
      <button type="submit" class="btn-danger">delete</button>
    </form>
  </div>
</div>"#,
        preview = banner_preview_html(asset, "banner preview"),
        csrf = escape_html(csrf_token),
        id = asset.id,
        target_picker = render_banner_target_picker(boards, asset.target_type, &asset.target_value),
        enabled = if asset.enabled { " checked" } else { "" },
        placement_controls = placement_controls,
        move_controls = move_controls,
    )
}

/// Renders a collection of saved banners or an empty-state message.
fn render_banner_asset_list(
    assets: &[BannerAsset],
    csrf_token: &str,
    boards: &[Board],
    show_placements: bool,
    empty_message: &str,
) -> String {
    if assets.is_empty() {
        return format!(r#"<p class="admin-meta-note">{empty_message}</p>"#);
    }
    assets
        .iter()
        .map(|asset| render_banner_asset_row(asset, csrf_token, boards, show_placements))
        .collect::<String>()
}

/// Renders custom favicon controls for one board.
fn render_board_favicon_controls(board: &Board, csrf_token: &str) -> String {
    let board_favicon_exists = crate::favicon::board_has_custom_favicon(&board.short_name);
    let board_favicon_version =
        crate::favicon::favicon_version_for_board(Some(&board.short_name)).unwrap_or_default();
    format!(
        r#"<div class="admin-subsection">
  <div class="admin-card-header board-card-edge-header">
    <h3>// favicon override</h3>
    <p>Give /{short}/ its own icon without changing the global site favicon.</p>
  </div>
  <div class="favicon-inline-row">
{board_favicon_preview}
<form method="POST" action="/admin/board/favicon" enctype="multipart/form-data" class="favicon-inline-form">
  <input type="hidden" name="_csrf" value="{csrf}">
  <input type="hidden" name="board_id" value="{id}">
  <label class="favicon-inline-label">
    {board_favicon_label}
    <input type="file" name="favicon" accept="image/png,image/jpeg,image/webp" required class="favicon-inline-input">
  </label>
  <button type="submit">{board_favicon_button}</button>
</form>
{board_favicon_clear}
</div>
  <p class="favicon-inline-status">{board_favicon_status}</p>
</div>"#,
        short = escape_html(&board.short_name),
        csrf = escape_html(csrf_token),
        id = board.id,
        board_favicon_preview = if board_favicon_exists {
            format!(
                r#"<img class="favicon-inline-preview" src="/boards/{short}/_favicon/favicon-32x32.png?v={version}" alt="/{short}/ favicon">"#,
                short = escape_html(&board.short_name),
                version = escape_html(&board_favicon_version)
            )
        } else {
            String::new()
        },
        board_favicon_label = if board_favicon_exists {
            "replace favicon"
        } else {
            "board favicon"
        },
        board_favicon_button = if board_favicon_exists {
            "replace"
        } else {
            "upload"
        },
        board_favicon_status = if board_favicon_exists {
            "Custom board favicon is active here and overrides the global favicon."
        } else {
            "No board-specific favicon set. This board uses the global favicon."
        },
        board_favicon_clear = if board_favicon_exists {
            format!(
                r#"<form method="POST" action="/admin/board/favicon/clear" class="favicon-inline-clear">
  <input type="hidden" name="_csrf" value="{csrf}">
  <input type="hidden" name="board_id" value="{id}">
  <button type="submit">clear</button>
</form>"#,
                csrf = escape_html(csrf_token),
                id = board.id
            )
        } else {
            String::new()
        },
    )
}

/// Renders banner mode, upload, and saved-banner controls for one board.
fn render_board_banner_controls(
    board: &Board,
    boards: &[Board],
    csrf_token: &str,
    board_banners: &[BannerAsset],
) -> String {
    let existing = render_banner_asset_list(
        board_banners,
        csrf_token,
        boards,
        true,
        "No board-specific banners uploaded yet.",
    );
    format!(
        r#"<div class="admin-subsection board-banner-settings-subsection">
  <div class="admin-card-header">
    <h3>// board banner settings</h3>
    <p>Add one or more banners for /{short}/. Uploading here switches this board to use its own banner set automatically.</p>
  </div>
  {upload_form}
  <p class="admin-meta-note">Exact 468x60 aspect ratio required. Minimum 468x60, recommended 936x120. Uploads are converted to WebP.</p>
  {existing}
</div>"#,
        short = escape_html(&board.short_name),
        upload_form = render_banner_upload_form(
            "/admin/board/banner",
            csrf_token,
            Some(board.id),
            boards,
            true,
            "add board banner",
        ),
        existing = existing,
    )
}

/// Renders the appearance settings card for one board.
fn render_board_appearance_card(
    board: &Board,
    boards: &[Board],
    csrf_token: &str,
    themes: &[crate::models::Theme],
    board_banners: &[BannerAsset],
    open_section: Option<&str>,
) -> String {
    let mut board_theme_options = String::new();
    for theme in themes.iter().filter(|theme| theme.enabled) {
        crate::templates::append_html(
            &mut board_theme_options,
            format_args!(
                r#"<option value="{slug}"{selected}>{label}</option>"#,
                slug = escape_html(&theme.slug),
                selected = if theme.slug == board.default_theme {
                    " selected"
                } else {
                    ""
                },
                label = escape_html(&theme.display_name)
            ),
        );
    }
    let appearance_section = format!("board-appearance-{}", board.short_name);
    let open_attr = if open_section.is_some_and(|section| section == appearance_section) {
        " open"
    } else {
        ""
    };
    let form_id = board_settings_form_id(board.id);
    format!(
        r#"<details class="board-settings-card" id="board-appearance-{short}"{open_attr}>
<summary>/{short}/ — {name} {nsfw_tag}</summary>
<div class="admin-subsection board-appearance-settings-subsection">
  <div class="admin-card-header board-card-edge-header">
    <h3>// board appearance</h3>
    <p>Theme selection, banner mode, favicon overrides, and board-specific banners live here.</p>
  </div>
  <div class="board-settings-grid">
    <label class="board-settings-field-compact">Board default theme
      <select name="default_theme" form="{form_id}">
        <option value=""{inherit_theme_selected}>Inherit site default</option>
        {board_theme_options}
      </select>
    </label>
    <label class="board-settings-field-compact">Board banner mode
      <select name="banner_mode" form="{form_id}">
        <option value="inherit"{banner_inherit_selected}>Rotate site-wide board banners</option>
        <option value="none"{banner_none_selected}>Hide banners on this board</option>
        <option value="override"{banner_override_selected}>Use this board's own banners</option>
      </select>
    </label>
  </div>
  <div class="board-settings-actions">
    <button type="submit" form="{form_id}">save board appearance</button>
  </div>
</div>
{board_favicon_controls}
{board_banner_controls}
</details>"#,
        short = escape_html(&board.short_name),
        name = escape_html(&board.name),
        nsfw_tag = if board.nsfw {
            r#"<span class="tag nsfw-tag">NSFW</span>"#
        } else {
            ""
        },
        open_attr = open_attr,
        form_id = escape_html(&form_id),
        inherit_theme_selected = if board.default_theme.is_empty() {
            " selected"
        } else {
            ""
        },
        banner_inherit_selected = if matches!(board.banner_mode, BoardBannerMode::Inherit) {
            " selected"
        } else {
            ""
        },
        banner_none_selected = if matches!(board.banner_mode, BoardBannerMode::None) {
            " selected"
        } else {
            ""
        },
        banner_override_selected = if matches!(board.banner_mode, BoardBannerMode::Override) {
            " selected"
        } else {
            ""
        },
        board_theme_options = board_theme_options,
        board_favicon_controls = render_board_favicon_controls(board, csrf_token),
        board_banner_controls =
            render_board_banner_controls(board, boards, csrf_token, board_banners),
    )
}
