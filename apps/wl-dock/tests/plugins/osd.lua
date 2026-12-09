-- On-screen displays and cards, for tests (not bundled). Messages are
-- for the instance whose `opts.key` (default 'level') the payload starts
-- with: `osd.show` 'light 40' shows its OSD at 40, `osd.card` 'light a'
-- shows the card 'a'. What it last heard closed shows as the card
-- 'heard'.
local ui = shell.ui
local key, level, heard = 'level', 0, ''

return {
  topics = { 'osd.show', 'osd.card' },
  setup = function(opts) key = opts.key or key end,
  on_message = function(msg)
    local to, arg = msg.payload:match('^(%S+) (%S+)$')
    if to ~= key then
      return
    end
    if msg.topic == 'osd.show' then
      level = tonumber(arg)
      shell.banner.show{ key = key, kind = 'osd', timeout = 0 }
    else
      shell.banner.show{ key = arg, timeout = 0 }
    end
  end,
  banner = function(k)
    if k == key then
      return ui.row{ gap = 10, ui.text(k .. ' ' .. level),
        ui.progress{ value = level / 100 } }
    elseif k == 'heard' then
      return ui.text(heard)
    end
    return ui.text(k)
  end,
  on_banner_closed = function(k, why)
    heard = k .. ' ' .. why
    shell.banner.show{ key = 'heard', timeout = 0 }
  end,
}

