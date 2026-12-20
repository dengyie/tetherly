package app.tetherly.pro;

import android.view.Surface;

interface ITetherlyProService {
    String ping() = 1;
    boolean grantProjectMedia(String packageName) = 2;
    boolean setScreenPowerOff(boolean off) = 3;
    boolean isScreenPowerOff() = 4;
    int createVirtualDisplay(String name, int width, int height, int dpi, in Surface surface) = 5;
    boolean resizeVirtualDisplay(int width, int height, int dpi) = 6;
    boolean setVirtualDisplaySurface(in Surface surface) = 7;
    void releaseVirtualDisplay() = 8;
    boolean launchAppOnDisplay(int displayId, String packageName) = 9;
    boolean injectMotion(
        int displayId,
        int action,
        int pointerCount,
        in int[] pointerIds,
        in float[] xs,
        in float[] ys,
        int source,
        int buttonState,
        long downTimeMs,
        long eventTimeMs
    ) = 10;
    boolean injectScroll(
        int displayId,
        float x,
        float y,
        float hScroll,
        float vScroll,
        long eventTimeMs
    ) = 11;
    boolean injectKey(
        int displayId,
        int action,
        int keyCode,
        int metaState,
        int repeatCount,
        long downTimeMs,
        long eventTimeMs
    ) = 12;
    boolean injectText(int displayId, String text) = 13;
    boolean performDeviceAction(int displayId, int action) = 14;
    boolean setClipboardText(String text) = 15;
    boolean registerClient(IBinder token) = 16;
    void destroy() = 16777114;
}
