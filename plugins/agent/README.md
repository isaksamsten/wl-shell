# Agent plugin for wl-dock

Answer Claude Code and Codex permission prompts from the dock. The prompt
previews the command, diff, patch, or other tool input. The plugin comes with wl-shell, and does nothing until you add it to your config.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it first.

From the root of the wl-shell checkout, copy this folder (its [`init.lua`](init.lua)) next
to your wl-dock config, under `plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/agent "$dock_config/plugins/"
```

If you use a custom config file, use its parent directory instead.

Add these settings to your wl-dock config (merge with any existing tables
and keep any other allowed topics):

```toml
[plugin.agent]
terminal = "foot"                  # Optional: app ID of the agents' terminal

[messages]
ask-topics = ["agent.permission"]  # Lets `wl-dock ask` wait for the prompt
```

No pinned widget is needed.

## Agent hooks

Merge the relevant hooks into your agent's configuration. Make sure
`wl-dock` is on the agent's `PATH`.

### Claude Code

In `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PermissionRequest": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "wl-dock ask --topic agent.permission --set agent=claude",
            "timeout": 600
          }
        ]
      }
    ],
    "Notification": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "wl-dock emit --topic agent.notify --set agent=claude"
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "wl-dock emit --topic agent.notify --set agent=claude"
          }
        ]
      }
    ]
  }
}
```

### Codex

In `~/.codex/hooks.json`, then trust the hook in `/hooks`:

```json
{
  "hooks": {
    "PermissionRequest": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "wl-dock ask --topic agent.permission --set agent=codex",
            "timeout": 600
          }
        ]
      }
    ]
  }
}
```

## Using the prompt

**Allow** and **Deny** answer the agent. The prompt never takes the keyboard
on its own: click it or bind `wl-dock area --focus`, then press Return to
allow or Escape to deny. Its buttons wait for `[area] arm` after it opens.

**Terminal** raises the agent's terminal and leaves the decision to the
agent's normal prompt. The agent also falls back to its normal prompt if
wl-dock isn't running, the prompt is dismissed (`wl-dock area --dismiss`),
or the request times out. `wl-dock ask` times out after 300 seconds by
default, before the hooks' 600-second limit. No answer is not approval.

With the included [`notifications`](../../apps/wl-dock/PLUGINS.md#notifications)
plugin enabled, decisions go into its history and `agent.notify` messages
appear as notifications. Without it, `agent.notify` lights up the dock.
**Terminal** and notification clicks look for a terminal window whose title
contains the project's folder name, falling back to the most recent window.
This uses `[integration] activate-command`.

## Options

Set these under `[plugin.agent]`:

| Option | Default | Meaning |
| --- | --- | --- |
| `terminal` | unset | App ID of the agents' terminal. Enables **Terminal** and notification clicks that raise it, and the dock lights up from its item. |
| `color` | `"#e5a50a"` | Attention color while a prompt waits. |
| `notify` | `"accent"` | Attention color for `agent.notify` without `notifications`. |
| `preview_lines` | `40` | Maximum lines in a preview. |
| `log` | `true` | Add decisions to the notification history. |

