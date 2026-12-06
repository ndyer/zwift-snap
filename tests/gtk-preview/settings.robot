*** Settings ***
Documentation    Opens and closes the Settings dialog, twice, in the standalone preview.
Resource         kvm.resource
Library          yarf_ocr.py
# saves every frame the suite captures when YARF_FRAME_DIR is set, for debugging failures
Library          yarf_frames.py

*** Test Cases ***
Settings Dialog Closes And Reopens Cleanly
    # The preview shows a pending install failure; the header (and so the Settings
    # button) is up as soon as that decision is on screen.
    Match Text    Zwift installation failed    30
    Open And Close Settings
    # A second cycle catches a dialog that cannot be presented again after it was
    # closed once. If closing the window destroys the reused dialog, this cycle's
    # Match Text times out: the Settings button appears to hang.
    Open And Close Settings
    # The launcher must still answer the failure decision afterwards, proving the
    # close did not wedge the GTK main loop.
    Click Target    Retry
    Match Text    Preview complete    30

*** Keywords ***
Open And Close Settings
    Click Target    Settings
    # The dialog's own note is unique to it: it is not on the launcher behind it.
    Match Text    Changes take effect the next time Zwift is launched    20
    Click Target    Close

Click Target
    [Arguments]    ${target}
    Move Pointer To ${target}
    Sleep    100ms
    Press LEFT Button
    Sleep    100ms
    Release LEFT Button
