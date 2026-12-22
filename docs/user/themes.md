# Themes and motion

Audience: people who use the Gameweaver web interface.

You choose a colour theme, Gamer Mode and how much motion the interface shows. The choices are saved to your account, so they follow you to every browser you sign in from; this browser also keeps a copy so the page starts in your theme.

![Account themes](../images/screenshots/account-themes.png)

![Dashboard in the Bright theme](../images/screenshots/dashboard-bright.png)

## Choose a theme

| Theme | Look |
| --- | --- |
| Dark | Default dark theme with purple and teal accents |
| Darker | Near-black surfaces for dim rooms |
| Hackerman | Green on black |
| Bright | Light theme with a white surface and blue accents |
| Custom 1 to 3 | Your own colours |

Open **Account > Themes** to pick a theme; it applies at once and is saved in the background. The **Account > Preferences** page has the same choices.

Until you pick a theme, Gameweaver follows your operating system: Bright when the system asks for a light scheme, Dark otherwise. Picking a theme overrides the system setting.

## Custom themes

Each custom theme has eleven colours: primary, secondary, tertiary, surface, background, title bar, navigation bar, success, info, warning and error. Every colour must be a six digit hex value such as `#C9E302`. Anything else is rejected.

Open **Account > Themes**, choose one of the three slots and edit its name and colours with the pickers or by typing hex values. The preview beside the form shows buttons, alerts, a section header and a card with a status border drawn in your colours, and a warning appears when text and its background are below a 4.5:1 contrast ratio. Changes are kept until you press **Save themes**; leaving the page with unsaved changes asks first.

Text and icon colours follow the primary and secondary colours, so choose colours that stay readable on your background.

### Share a theme

**Export theme** downloads the open slot as `gameweaver-theme.json`. **Import a theme file** reads such a file, checks it and shows a preview; **Use in this slot** puts it into the open slot and you save it as usual. A file that is not a Gameweaver theme, is larger than 16 KiB, or has a colour that is not `#RRGGBB` is refused.

## Gamer Mode

Gamer Mode turns on the rainbow text and rainbow borders. Glowing halos appear when you hover a widget and on running servers, to keep the page light on your graphics card.

## Motion

The background and many status indicators animate. Motion has three settings:

| Setting | Effect |
| --- | --- |
| System | Follow the operating system "reduce motion" setting |
| Reduced | Stop all looping animation and show a still background |
| Full | Always animate, even if the system asks for reduced motion |

Animations also pause while the tab is hidden.

## Avatar

Open **Account** to choose a picture. PNG, JPEG and WebP files are accepted up to the limit in the `users.avatar_max_bytes` setting (1 MiB by default; an Admin can change it under Settings). The server decodes the picture and stores it again as a PNG of at most 256 by 256 pixels, so metadata such as location data is removed. SVG files are refused. **Remove picture** goes back to your initials.

## Accessibility

All four built-in themes (Dark, Darker, Hackerman and Bright) meet the WCAG 2.2 AA contrast ratio of 4.5:1 for text, including status badges and buttons. To keep that ratio, the success, info, error, primary and warning colours of Dark, Darker and Bright were adjusted slightly. Custom themes keep the colours you choose, so check their contrast yourself.

If animation bothers you, set **Motion** to **Reduced**; the interface also follows the operating system "reduce motion" setting while Motion is on **System**. Every control can be reached and used with the keyboard, and the focused control always shows a 2px outline.
