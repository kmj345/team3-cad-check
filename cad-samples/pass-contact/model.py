"""Two 10 mm blocks, positioned in millimetres."""
import cadquery as cq

# @main_component fixed_block
MOVING_X_MM = 10.0

fixed_block = cq.Solid.makeBox(10, 10, 10)
moving_block = fixed_block.translate((MOVING_X_MM, 0, 0))

assembly = cq.Assembly(name="two_blocks")
assembly.add(fixed_block, name="fixed_block", color=cq.Color(0.22, 0.46, 0.70))
assembly.add(moving_block, name="moving_block", color=cq.Color(0.94, 0.66, 0.29))
