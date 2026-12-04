# Phone chat chrome, three layouts

Phone width means under 720 pt, the same breakpoint the app's phone shell uses.

## A: one slim status line

```
[=] AGENTS ISSUES 0 ... [NEW] [...]
> idle  Supervisor  autopilot paused        <- one line, tap to expand
-------------------------------------------
 transcript
-------------------------------------------
 message box
 M high                     [+] [mic] [SEND]
```

The chips, title, autopilot panel and triage panel sit behind the `>` on the status line. Tapping it opens exactly the panels the desktop shows.

## B: chrome scrolls with the transcript

```
[=] AGENTS ISSUES 0 ... [NEW] [...]   <- scrolls away
 chips, title, autopilot, triage      <- scrolls away
 transcript
 message box
```

The chrome is the top of the scroll area and returns when the user scrolls to the top. The transcript has full height after the first swipe, but the chrome is unreachable mid transcript and the scroll area has to lay out a variable header, which breaks the cached entry heights.

## C: only what needs attention

```
[=] AGENTS ISSUES 0 ... [NEW] [...]
 autopilot paused, 5 proposals        <- shown only when something is wrong
 transcript
```

Nothing is shown when everything is fine. The autopilot controls and the chips are then unreachable until a problem appears, which hides features.

## Choice: A

A keeps every control one tap away and shows the same single line at all times, so the layout never jumps. B fights the transcript's measured heights. C hides controls. The line also takes the attention signal from C: it is tinted when the autopilot is paused or the log has open questions.

The composer's second row stays one line (model, thinking, context), and ATTACH and SPEAK become the icon keys `+` and `mic` beside SEND.
