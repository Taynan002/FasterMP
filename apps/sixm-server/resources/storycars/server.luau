-- A game in story mode sends the looks of the car its player drives as one
-- line of hex fields (see mods/sixm story_car_looks.rs). It goes on to
-- everyone with the sender's id; each game checks the parts itself before
-- it fits any.
local EVENT = "sixm:storycar"

-- A car taken, a repaint and the repeat every 15 s fit well inside this.
net.limit(EVENT, 8, 4000)

net.on(EVENT, function(src: number, line: any)
	if type(line) == "string" and #line >= 39 and #line <= 4200 and string.match(line, "^[%x;]+$") then
		net.emit(-1, EVENT, src, line)
	end
end)
