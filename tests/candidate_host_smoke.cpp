#include "candidate_host.h"
#include "identity.h"
#include <cassert>
#include <cstdio>
HMODULE module = nullptr;
long objects = 0;
unsigned picks = 0;
LONG pickedSequence = 0;
WPARAM pickedIndex = 0;
unsigned scrolls = 0;
bool scrollForward = false;
LONG scrollSequence = 0;
LRESULT CALLBACK receive(HWND window,UINT message,WPARAM wp,LPARAM lp) {
    if (message == WM_APP+42) { ++picks; pickedSequence = (LONG)lp; pickedIndex = wp; return 0; }
    if (message == WM_APP+43) { ++scrolls; scrollForward = wp != 0; scrollSequence = (LONG)lp; return 0; }
    return DefWindowProcW(window,message,wp,lp);
}
int wmain(int argc,wchar_t** argv) {
    assert(argc >= 2); assert(SUCCEEDED(CoInitializeEx(nullptr,COINIT_APARTMENTTHREADED)));
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    module = LoadLibraryW(argv[1]); assert(module); SetEnvironmentVariableW(L"SHANJIE_VERIFY_UI",L"1");
    WNDCLASSW wc{}; wc.lpfnWndProc = receive; wc.hInstance = GetModuleHandleW(nullptr); wc.lpszClassName = L"ShanjieSurfaceSmoke"; RegisterClassW(&wc);
    auto callback = CreateWindowW(wc.lpszClassName,L"",0,0,0,0,0,HWND_MESSAGE,nullptr,wc.hInstance,nullptr);
    auto foreground = GetForegroundWindow();
    {
        CandidateHost presenter; assert(presenter.start(callback));
        assert(!presenter.shown()); DWORD process = 0; GetWindowThreadProcessId(presenter.window(),&process); assert(process == GetCurrentProcessId());
        shanjie::Snapshot frame; frame.candidates = {L"你",L"妳",L"擬",L"禰",L"妮",L"尼",L"倪",L"泥",L"逆"}; frame.selected = 1; frame.total = 9;
        Preferences preferences; preferences.theme = 1; RECT caret{100,100,101,140}; presenter.publish(frame,preferences,caret,96,true);
        assert(presenter.shown()); assert(GetForegroundWindow() == foreground); assert(SendMessageW(presenter.window(),WM_MOUSEACTIVATE,0,0) == MA_NOACTIVATE);
        assert(!GetWindow(presenter.window(),GW_OWNER));
        RECT bounds{},client{}; GetWindowRect(presenter.window(),&bounds); GetClientRect(presenter.window(),&client);
        assert(bounds.right < -10000 && bounds.bottom < -10000); assert(client.right == bounds.right-bounds.left && client.bottom == bounds.bottom-bounds.top);
        std::printf("Native click geometry: dpi=%u client=%ldx%ld\n",GetDpiForWindow(presenter.window()),client.right,client.bottom);
        // Nine rows, and a click on row three picks index 2 under the current sequence.
        // The window carries a shadow margin around the panel (candidate.rs TOP and BOTTOM: 34 DIPs).
        LONG margin = MulDiv(34,GetDpiForWindow(presenter.window()),96);
        assert(client.bottom-margin > MulDiv(9*24,GetDpiForWindow(presenter.window()),96));
        auto pump = [] {
            MSG message{};
            while (PeekMessageW(&message,nullptr,0,0,PM_REMOVE)) DispatchMessageW(&message);
        };
        const auto third = MAKELPARAM(client.right/2,(LONG)(client.bottom*(2.5/9.0)));
        const auto fourth = MAKELPARAM(client.right/2,(LONG)(client.bottom*(3.5/9.0)));
        SendMessageW(presenter.window(),WM_LBUTTONUP,0,third);
        pump();
        assert(picks == 0 && "Releasing the mouse alone must not pick a candidate");
        SendMessageW(presenter.window(),WM_LBUTTONDOWN,MK_LBUTTON,third);
        SendMessageW(presenter.window(),WM_LBUTTONUP,0,fourth);
        pump();
        assert(picks == 0 && "Dragging to another candidate must not pick it");
        SendMessageW(presenter.window(),WM_LBUTTONDOWN,MK_LBUTTON,third);
        SendMessageW(presenter.window(),WM_LBUTTONUP,0,third);
        pump();
        assert(picks == 1 && pickedIndex == 2 && pickedSequence == presenter.sequence());
        auto wheel = [&](short delta) {
            SendMessageW(presenter.window(),WM_MOUSEWHEEL,MAKEWPARAM(0,delta),0);
            pump();
        };
        wheel(-WHEEL_DELTA);
        assert(scrolls == 1 && scrollForward && scrollSequence == presenter.sequence());
        preferences.verticalCandidates = false;
        presenter.publish(frame,preferences,caret,96,true);
        wheel(-WHEEL_DELTA);
        assert(scrolls == 1 && "A single horizontal page cannot scroll");
        // Nine horizontal columns (one page a row) retain the core indices, including clicks in later rows.
        frame.columns = 9; frame.total = 27;
        for(int i=9;i<27;i++)frame.candidates.push_back(L"候選"+std::to_wstring(i+1));
        frame.selected = 10; presenter.publish(frame,preferences,caret,96,true);
        RECT grid{}; GetClientRect(presenter.window(),&grid);
        assert(grid.right > client.right);
        const auto cell = MAKELPARAM(MulDiv(35,GetDpiForWindow(presenter.window()),96),grid.bottom/2);
        SendMessageW(presenter.window(),WM_LBUTTONDOWN,MK_LBUTTON,cell);
        SendMessageW(presenter.window(),WM_LBUTTONUP,0,cell);
        pump();
        assert(picks == 2 && pickedIndex == 9);
        wheel(-WHEEL_DELTA/2);
        assert(scrolls == 1);
        wheel(-WHEEL_DELTA/2);
        assert(scrolls == 2 && scrollForward && scrollSequence == presenter.sequence());
        wheel(2*WHEEL_DELTA);
        assert(scrolls == 3 && !scrollForward && scrollSequence == presenter.sequence());
        SendMessageW(presenter.window(),WM_LBUTTONDOWN,MK_LBUTTON,cell);
        presenter.publish(frame,preferences,caret,96,true);
        SendMessageW(presenter.window(),WM_LBUTTONUP,0,cell);
        pump();
        assert(picks == 2 && "A replaced frame ends the previous click");
        presenter.hide();
        wheel(-WHEEL_DELTA);
        assert(scrolls == 3);
        preferences.verticalCandidates = true;
        shanjie::Snapshot englishHint;
        englishHint.englishRunLen = 5;
        presenter.publish(englishHint,preferences,caret,96,true);
        assert(presenter.shown());
        englishHint.englishRunLen = 0;
        presenter.publish(englishHint,preferences,caret,96,true);
        assert(!presenter.shown());
        shanjie::Snapshot englishRow;
        englishRow.total = 1;
        englishRow.candidates = {L"KeyboardPredictionCompletion"};
        englishRow.prediction = true;
        englishRow.englishRunLen = 1;
        presenter.publish(englishRow,preferences,caret,96,true);
        assert(presenter.shown());
        wheel(-WHEEL_DELTA);
        assert(scrolls == 4 && scrollForward && scrollSequence == presenter.sequence());
        englishRow.predictionPending = true;
        presenter.publish(englishRow,preferences,caret,96,true);
        wheel(-WHEEL_DELTA);
        assert(scrolls == 4 && "A pending prediction cannot be scrolled");
        presenter.hide(); assert(!presenter.shown()); assert(pickedSequence != presenter.sequence());
        for (auto notification : {WM_SETTINGCHANGE,WM_THEMECHANGED,WM_DWMCOLORIZATIONCOLORCHANGED}) {
            SendMessageW(presenter.window(),notification,0,0);
            assert(!presenter.shown());
        }
    }
    DestroyWindow(callback); FreeLibrary(module); CoUninitialize();
    std::puts("PASS: in-process native candidates, mouse selection, stale click sequence, no activation, no frame, hide/reopen");
}
