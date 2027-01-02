# Factory Alerts Slack app branding

Set these by hand in the Slack app settings (api.slack.com/apps → factoryalerts →
Basic Information → Display Information). Only the display name and icon change:
the bot user, its scopes and `#factory-alerts` stay as they are.

![Factory Alerts icon](factory-alerts-icon-1024.png)

| Setting | Value |
| --- | --- |
| App icon | `factory-alerts-icon-1024.png` (1024 × 1024 PNG, full square; Slack rounds the corners) |
| Display name | `Factory Alerts` |
| Short description | `What is affected, what to do next, and when it recovers.` |
| Background color | `#3154D5` |

The icon is Design Studio's final artwork: the full-bleed Factory A3 ridge mark
(`final/app-icon.svg`) scaled uniformly to 1024 px, with the mark inside the
central 80% safe area on the `#3154D5` field. The background color is that field
color. Slack uses one icon at every size; the full mark reads at the 36 px avatar
size, and the thin ridge turns faint at 16 px. The icon never changes color to show
alert status; status lives in the message's color bar, emoji and status word
([message contract](../../alerts.md#slack-message-contract)).

`factory-alerts-icon-1024.svg` is the source. Render the PNG from it without
redrawing, for example with resvg:

```sh
resvg -w 1024 -h 1024 docs/brand/slack/factory-alerts-icon-1024.svg docs/brand/slack/factory-alerts-icon-1024.png
```
