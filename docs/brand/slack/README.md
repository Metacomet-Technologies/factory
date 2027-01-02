# factoryalerts Slack app branding

Set these by hand in the Slack app settings (api.slack.com/apps → factoryalerts →
Basic Information → Display Information). Nothing here changes the bot's scopes.

![factoryalerts icon](factory-alerts-icon-1024.png)

| Setting | Value |
| --- | --- |
| App icon | `factory-alerts-icon-1024.png` (1024 × 1024 PNG; Slack takes 512 to 2000 px squares) |
| Display name | `factory alerts` |
| Short description | `Tells you when the factory needs you: what broke, what it affects and what to do.` |
| Long description | `Posts to #factory-alerts when a factory machine, service, CI runner, backup, network link or the UPS needs attention, and replies in the thread when it's back to normal. Each message starts with what it means and what to do, then the numbers and links to the dashboard.` |
| Background color | `#3154D5` |

The icon is the factory mark from the kiosk's committed logo
(`kiosk/public/lockup-dark.svg`: cream `#F6F2E9` panels and ridge, `#D0D9FF` bar)
on the logo's brand blue `#3154D5`, the same artwork and placement as
`kiosk/public/icon-512.png`, redrawn from the vector at 1024 px. The mark keeps its
shape at Slack's 36 px avatar size. The background color matches the icon, and the
same blue is the neutral color bar on info and test messages
([message contract](../../alerts.md#slack-message-contract)).

To regenerate the icon, render the mark paths of `lockup-dark.svg` (everything
before the wordmark) with the bar recolored to `#D0D9FF`, trim, scale to
734 × 658 px and composite it at (144, 176) on a 1024 px `#3154D5` square, which
is twice the placement in `icon-512.png`.
