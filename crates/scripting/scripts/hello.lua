-- Demo script: runs through the same ScriptEngine API as everything else.
local coin = create_object("coin", "sprite", 2, 1, 0)
set_property(coin, "asset", "sprites/coin.png")
print("hello.lua: created coin " .. coin)
