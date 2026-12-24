# The tests TEST-FOR-US.cmd offers (scripts\tester.ps1 reads this file; it is data, no code runs from it). ASCII only.
# A release changes this list, not the script. The first rows are the most wanted: a PC is offered the first
# `Offer` rows that fit it and that it has not done with this version yet.
#
#   Id         short name, used in the answers file. Never use one again for another test.
#   Title      what the player reads. Say what it is for, not the switch: they must not know which start has it.
#   Text       one or two simple sentences.
#   Env        the switches of the start WITH. The start WITHOUT has none of them, also when the player's
#              victory-settings.txt names them (put back afterwards).
#   Without    switches of the start WITHOUT, for one the F1 menu also keeps in the game's own settings.ini: with
#              nothing said, the choice saved there would count. Left out: nothing is set.
#   Both       switches both starts get. {fresh} is a new empty folder, one for each of the two starts, made in the
#              folder of the game's files (the program refuses one below the Xiaohu folder) and deleted afterwards.
#   Who        which PCs. All that are named must fit:
#                Card            'amd', 'intel' or 'nvidia'
#                CardName        words the card's name must match (a regular expression)
#                CardMBBelow     less memory of its own than this; a card whose memory cannot be read does not fit
#                RamGBFrom       at least this much memory in the PC
#                Cpu             'intel' or 'amd'
#                SlowCores       exactly so many slow cores
#                FastCoresFrom   at least so many fast cores
#                FastHalves      $true: the fast cores have two threads each
#                FrameGenFrom    frame generation at least so many times
#                FrameGenTo      frame generation at most so many times (0 = it is off)
#                Wide169         $true: the main monitor is 16:9, up to 4K
#                Window          $true: "Window mode" is automatic (nobody chose a window or full screen)
#                NoVSync         $true: V-Sync is off
#   Files      files that must be there, from the Xiaohu folder on
#   Minutes    for the whole test, both starts
#   Risk       what could happen, in simple words. Left out: the usual words.
#   Before     something the player does before each of the two starts. They may skip it; it is noted.
#   Steps      what to do in the game. Left out: the usual steps.
#   FreeGB     free space the test needs on the drive of the game's files
#   Tries      so many starts are made if the game crashes (left out: 1)
#
# A row is left out by itself when the game program does not know one of its switches.
@{
    Offer = 2
    Tests = @(
        @{
            Id = 'amd-shaders'
            Title = 'Faster graphics programs for Radeon cards'
            Text = 'We have faster versions of some graphics programs (shaders). They work on NVIDIA cards. We need to know if they work on yours.'
            Env = @{ XIAOHU_REPLACE_AMD_SET = 'safe' }
            Both = @{ XIAOHU_CARD_TIMES = 'full' }
            Who = @{ Card = 'amd' }
            Files = @('target\shader-replace\portable\*.dxil')
            Minutes = 30
            Risk = 'The game could freeze or close, or a part of the picture could look wrong. One of the two starts can take much longer to load. That is normal.'
        }
        @{
            Id = 'first-start-amd'
            Title = 'A shorter first start on Radeon cards'
            Text = 'We want to make the long first start shorter. Both starts build the shaders again, so both take long.'
            Env = @{ XIAOHU_FIRST_START = '1' }
            Both = @{ XIAOHU_PIPELINE_CACHE_DIR = '{fresh}' }
            Who = @{ Card = 'amd' }
            Minutes = 60
            FreeGB = 12
            Tries = 4
            Risk = 'The game could close while it loads. Then we start it again. The game keeps the shaders it has now in its own folder.'
            Before = 'Open AMD Software, then Settings, then Graphics. Press "Reset Shader Cache". Your other games will build their shaders one more time, and so will this one after the test.'
            Steps = @(
                'Wait until the menu is there and load your save. This can take 15 minutes or more.'
                'Play for ten minutes, as you like.'
                'Load the same save one more time.'
                'Quit the game from its own menu.'
            )
        }
        @{
            Id = 'first-start-intel'
            Title = 'A shorter first start on Intel cards'
            Text = 'We want to make the long first start shorter. Both starts build the shaders again, so both take long.'
            Env = @{ XIAOHU_FIRST_START = '1' }
            Both = @{ XIAOHU_PIPELINE_CACHE_DIR = '{fresh}' }
            Who = @{ Card = 'intel' }
            Minutes = 60
            FreeGB = 12
            Tries = 4
            Risk = 'The game could close while it loads. Then we start it again. The game keeps the shaders it has now in its own folder.'
            Steps = @(
                'Wait until the menu is there and load your save. This can take 15 minutes or more.'
                'Play for ten minutes, as you like.'
                'Load the same save one more time.'
                'Quit the game from its own menu.'
            )
        }
        # 3x and more needs both switches: with the first alone those factors keep their usual times, so the start
        # without any is also the one without ..._MULTI.
        @{
            Id = 'even-frames-multi'
            Title = 'Smoother frame generation, 3x and more'
            Text = 'Frame generation should show its pictures at even times. We cannot try 3x and more on our own PC.'
            Env = @{ XIAOHU_FG_EVEN_SHOW = '1'; XIAOHU_FG_EVEN_SHOW_MULTI = '1' }
            Without = @{ XIAOHU_FG_EVEN_SHOW = '0' }
            Who = @{ Card = 'nvidia'; CardName = 'RTX\s*50\d\d'; FrameGenFrom = 3; NoVSync = $true }
            Minutes = 25
        }
        @{
            Id = 'even-frames-2x'
            Title = 'Smoother frame generation, 2x'
            Text = 'Frame generation should show its pictures at even times. We want to know if it does on RTX 50 cards.'
            Env = @{ XIAOHU_FG_EVEN_SHOW = '1' }
            Without = @{ XIAOHU_FG_EVEN_SHOW = '0' }
            Who = @{ Card = 'nvidia'; CardName = 'RTX\s*50\d\d'; FrameGenFrom = 2; FrameGenTo = 2; NoVSync = $true }
            Minutes = 25
        }
        @{
            Id = 'hybrid-room'
            Title = 'More room on processors with fast and slow cores'
            Text = 'Your processor has fast and slow cores. We want the game to use them better.'
            Env = @{ XIAOHU_HYBRID_POOL_ROOM = 'halves' }
            Who = @{ Cpu = 'intel'; SlowCores = 4; FastCoresFrom = 4; FastHalves = $true; FrameGenFrom = 2 }
            Minutes = 25
        }
        @{
            Id = 'upload-ahead'
            Title = 'Fewer short stops on cards with less memory'
            Text = 'The game sometimes stops for a moment when new streets load. We want to stop that.'
            Env = @{ XIAOHU_UPLOAD_HEAP_AHEAD = '1' }
            Who = @{ CardMBBelow = 10000; RamGBFrom = 15 }
            Minutes = 25
            Steps = @(
                'Load your save. Take the same save both times.'
                'Stand still for one minute.'
                'Drive through the city for five minutes. Take the same streets both times.'
                'Quit the game from its own menu.'
            )
        }
        @{
            Id = 'cover-equal'
            Title = 'Smoother picture on 16:9 monitors'
            Text = 'Windows can slow down a game that plays in a window. We want to go around that. The game may fill the whole screen in one start and not in the other.'
            Env = @{ XIAOHU_FLIP_COVER_EQUAL = '1' }
            Without = @{ XIAOHU_FLIP_COVER_EQUAL = '0' }
            Who = @{ Wide169 = $true; Window = $true }
            Minutes = 25
            Steps = @(
                'Load your save. Take the same save both times.'
                'Stand still for one minute.'
                'Turn around slowly for one minute.'
                'Walk or drive through the city for three minutes. Take the same way both times.'
                'Press Alt+Tab to leave the game and to come back, once.'
                'Quit the game from its own menu.'
            )
        }
    )
}
