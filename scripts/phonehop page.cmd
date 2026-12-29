@echo off
rem Opens phonehop in the browser. Leave this window open meanwhile.
"%~dp0phonehop.exe" gui
if errorlevel 1 pause
