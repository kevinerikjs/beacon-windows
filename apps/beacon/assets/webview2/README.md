# WebView2Loader.dll

Beacon's windows are HTML pages in Microsoft Edge WebView2. `WebView2Loader.dll` finds the
WebView2 runtime that ships with Windows 11; beacon.exe needs it next to it to start.

These copies come from Microsoft's WebView2 SDK (NuGet package Microsoft.Web.WebView2, as
bundled in the webview2-com-sys 0.38.2 crate). The SDK license allows shipping the loader
with an app. `build.rs` copies the one for the target architecture next to beacon.exe.
