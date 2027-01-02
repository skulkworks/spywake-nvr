# Keys of the web client

Every key, by the screen it works on. `?` shows the same list in the web client, with the part for the screen you are on first. `⌘` is `Ctrl` on a computer that isn't a Mac. Keys that are about events are listed only where the server detects something.

The code keeps the same table in `web/src/ui/keys.ts`, and `web/tests/keys.test.ts` fails when the two differ.

<!-- key table: start -->
## Anywhere

Not while typing in a field, nor with ⌘ or Ctrl held (but ⌘ where shown).

| Keys | Action | Not when |
| --- | --- | --- |
| ? | This sheet: open or close it | — |
| Esc | Close this sheet, and put the focus back where it was | — |
| ⌘, | Settings, also while typing in a field | Signed out, or while a menu, sheet or other layer is open (it waits) |

## Grid

Not while typing in a field, with a modifier held (but ⌘ where shown), for a key held down, while arranging, or with a menu or sheet open.

| Keys | Action | Not when |
| --- | --- | --- |
| 1–0 | Open camera 1 to 10, in the grid’s order | — |
| Enter Space | Open the camera whose tile has the focus | Space at a recorded time (it plays or pauses) |
| Drag over it ⌘ scroll | Open a camera on part of its picture | — |
| T | All-cameras timeline on or off | — |
| Esc | Close the all-cameras timeline | While it is closed |
| Space | Play or pause the grid | While live |
| [ ] | Previous or next event on any of the cameras (without events: the previous or next recording) | While live (but [ with the timeline open) |
| A | Arrange this grid | With no cameras in it |
| V | Events | — |
| F | Full screen on or off | Where the browser has no full screen (iPhone) |
| I | Performance figures on each tile, on or off | — |
| B | Detection boxes on or off (kept on this device) | With no cameras in it |
| W | Fill the tiles with their pictures, or show them whole (kept on this device) | With no cameras in it |

## Arranging the grid

While arranging (A). Not while typing in a field, with ⌘ or Ctrl held, or for a key held down; while a tile is dragged, only Esc; while the size picker is open, only its own keys (arrows, Enter, Space) and Esc.

| Keys | Action | Not when |
| --- | --- | --- |
| ← → ↑ ↓ | Move the focus between tiles (from none, to the first) | — |
| ⌥← ⌥→ ⌥↑ ⌥↓ [ ] | Move the focused camera earlier or later (Fit all turns into columns) | With no tile focused |
| S | The focused camera’s size picker | With no tile focused |
| Enter | Done: keep the layout on this device | With the focus on a button, link or field (it takes its own Enter) |
| Esc | A step back: put a dragged tile back, else close the size picker, else stop arranging without keeping the changes | — |

## All-cameras timeline

On the grid while the timeline is open. Tab moves between the time track, camera names and controls.

| Keys | Action | Not when |
| --- | --- | --- |
| ← → Home End | The span from 1 h to 24 h, with the focus on its slider | — |
| ← → Home End | Seek the grid or return to live, with the focus on the time track | — |
| [ ] | Previous or next event on any of its cameras; [ also from live, and ] past the newest goes live (without events: the previous or next recording, away from live) | — |
| Enter | Open that camera at the grid time, with its timeline | Unless a camera’s name has the focus |

## Camera

Not while typing in a field, with a modifier held (but ⌘ where shown), for a key held down, or with a menu, the camera list or a sheet open.

| Keys | Action | Not when |
| --- | --- | --- |
| T | Timeline on or off | — |
| V | The camera’s events on or off | On a phone, or a tablet held upright (the list comes with the timeline) |
| Esc | One step back: cancel a zoom selection being dragged, else end Enhance, else end the area search, else shut the talk bar, else leave a cluster on the timeline, else reset the picture’s zoom, else take the timeline down, else the events, else go back (to Events when the camera was opened from there, else to the grid) | — |
| 1–0 | Switch to camera 1 to 10 in the grid’s order, keeping the timeline and the events up or down, and the time | 0 with the timeline up (it is the timeline’s 1 h) |
| C | Choose camera | With no other camera to switch to |
| ↑ ↓ | Newer or older event in the camera’s list | Without the list on screen; with the focus on a slider or the timeline |
| ⌘↑ ⌘↓ | Zoom the picture in or out around its centre, repeating while held | — |
| Drag over it | Zoom to that part of the picture | — |
| ⌘ scroll | Zoom the picture around the pointer | — |
| Scroll ⌘ drag | Move the zoomed picture | — |
| S | Snapshot of the picture on screen | — |
| O | Switch between the enhanced picture and the original | Without an enhanced picture |
| E | The Save clip menu, on its first entry (Save event when an event is selected), in the timeline’s row or, with the timeline down, in the bar over the picture | For a camera that has never recorded |
| F | Full screen on or off (the timeline and the events go down for it) | Where the browser has no full screen (iPhone) |
| W | Fill the space with the picture, or show it whole (kept on this device) | On a phone or tablet held upright (always whole) |
| I | Performance figures on or off (kept on this device, the grid’s too) | Away from live (they are the live picture’s) |
| M | The camera’s sound on or off (every camera opens silent) | Where its sound is off or not yours to hear |
| H | Held: talk through the camera | With the talk bar shut (its button is beside the sound’s) |
| B | Detection boxes on or off (kept on this device) | Where the camera has no detection |

## Timeline and playback

In the camera view, timeline up or down, for a camera that has recordings; as the camera’s keys, but ⇧ only where shown.

| Keys | Action | Not when |
| --- | --- | --- |
| Space | Play or pause | With the focus on a button or a link (Space presses it) |
| ← → | 10 s back or forward | With the focus on the zoom slider or the play bar’s line (its own keys move it) |
| ⇧← ⇧→ | 1 min back or forward | With the focus on the zoom slider (its own keys move it) |
| PgUp PgDn | 1 h back or forward | With the focus on the zoom slider (its own keys move it) |
| ⇧PgUp ⇧PgDn | Previous or next day, at the same time | With the focus on the zoom slider (its own keys move it) |
| R | Back 30 s, also from live | — |
| [ ] | Previous or next event on the timeline (without events: the previous or next break in recording) | — |
| , . | One picture back or forward | Unless paused away from live |
| J K L | Slower, normal speed, faster | While live |
| − = | Zoom the timeline out or in | With the timeline down |
| 0 | Timeline back to 1 h | With the timeline down (0 is then camera 10) |
| G | Go live | — |
| ↑ ↓ | 10 s forward or back, with the focus on the timeline (a slider: the keys above move it too) | In the Events player (its timeline takes no focus) |
| ⌥ while dragging | No snapping to events and footage | — |

## Events

Not while typing in a field, with ⌘, Ctrl or ⌥ held (but ⌘ where shown), or with Filters or the day menu open (their keys are their own).

| Keys | Action | Not when |
| --- | --- | --- |
| / ⌘F | Search events | On a server that can’t search |
| Enter Esc ↑ ↓ | In the search: search now; clear it; move through what it found | — |
| ↑ ↓ | Newer or older event, by row, also with the focus in the player (of a search: a better or a lesser match) | — |
| Enter | Open the focused or selected event in the camera view | — |
| P V A | People, vehicles, animals: filter on or off | For a key held down |
| M | Plain motion: filter on or off (it takes turns with the classes) | Unless plain motion is listed (Settings, Viewing), or for a key held down |
| ← → | Previous or next day | Unless the list has the focus |
| C | Open Filters | For a key held down |
| X | Clear every filter, and the search | For a key held down |
| Esc | Close Filters or the day menu, else leave a cluster on the player’s timeline, else close the player, else end the search | — |

## Events player

The camera view inside Events: every other key is the Events screen’s. Not with a menu open.

| Keys | Action | Not when |
| --- | --- | --- |
| Space | Play or pause | With the focus on a button or a link |
| , . | One picture back or forward | Unless paused |
| W | Fill the space with the picture, or show it whole | On a phone or tablet held upright (always whole) |
| B | Detection boxes on or off | Where the camera has no detection |

## Settings

Not while typing in a field, or with a sheet open.

| Keys | Action | Not when |
| --- | --- | --- |
| / ⌘F | Search settings | — |
| Enter Esc | In the search: open the first match; clear it | — |
| ↑ ↓ | The section above or below, opened | Unless the focus is in the sidebar’s list |
| Esc | Back: on a phone, from a section to the list | — |

## Menus, lists and sheets

While one is open its keys are its own: none reaches the screen behind it. Not with a modifier held (but ⇧Tab), nor while composing; a held Esc closes one layer, a held arrow keeps moving.

| Keys | Action | Not when |
| --- | --- | --- |
| Esc | Close the topmost one, and put the focus back on what opened it | While a zoom selection is being dragged (Esc cancels it first) |
| Tab ⇧Tab | Move between its controls, staying inside it | — |
| ↑ ↓ | Move through a menu or the camera list | — |
| Home End | First or last camera in the camera list | In its filter (they move the caret) |
| Enter | Choose the item, or open the highlighted camera | — |
| Letters | Filter the camera list by name | With fewer than 8 cameras (no filter) |
<!-- key table: end -->
