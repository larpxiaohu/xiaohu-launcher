# Frame generation tools

Set `XIAOHU_OPTISCALER=1` to recognize an installed OptiScaler and read the FrameGen section of OptiScaler.ini beside victory.exe. The alias is `VICTORY_OPTISCALER`. If OptiScaler requests DLSS-G input and Streamline is available, the runtime selects Streamline unless you explicitly select another backend.

In the settings menu, MFG Unlocker is under **Frame Gen / Performance**, immediately below Frame generation. Its separate switch is `XIAOHU_MFG_UNLOCKER=1`. Both settings default to off. The runtime identifies installed tools by their product or original filename in the version resource. The diagnostic reports the missing runtime filename if Streamline is incomplete.

Through Streamline, DLSS frame generation generates only while the game is the window in front and resumes automatically when focus returns. `play.log` logs `no generated frame is shown while the game is not the window in front` once while obscured, and `generated frames are shown again` afterwards. If the game is in front and nothing is generated, the warning names the reason reported by DLSS-G.
