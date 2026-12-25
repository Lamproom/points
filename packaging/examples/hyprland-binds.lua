-- Points on the volume keys, for a Hyprland Lua config (binds.lua). Each
-- key shows Points' pop-up, naming the device that changed.
hl.bind("XF86AudioRaiseVolume", hl.dsp.exec_cmd("points vol +5"), { repeating = true, description = "Volume up" })
hl.bind("XF86AudioLowerVolume", hl.dsp.exec_cmd("points vol -5"), { repeating = true, description = "Volume down" })
hl.bind("XF86AudioMute", hl.dsp.exec_cmd("points mute"), { description = "Mute" })
hl.bind("XF86AudioMicMute", hl.dsp.exec_cmd("points mute --input"), { description = "Mute the microphone" })
hl.bind("SUPER + M", hl.dsp.exec_cmd("points mute-workspace"), { description = "Mute this workspace's apps" })
-- Hold to hear the apps a muted workspace holds (workspace 10's games), and
-- let go to send them back to the silent sink.
hl.bind("SUPER + SHIFT + M", hl.dsp.exec_cmd("points listen on"), { description = "Hold to hear held apps" })
hl.bind("SUPER + SHIFT + M", hl.dsp.exec_cmd("points listen off"), { release = true, description = "Release to hold them again" })
