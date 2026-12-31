package dev.rustnative.android;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.net.Uri;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebResourceRequest;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.MediaController;
import android.widget.VideoView;
import java.util.Collections;

/**
 * Host content (`foreign.rs`): what the host draws for the framework —
 * a web page ({@link WebView}), media with the host's controls
 * ({@link VideoView}), a camera's live preview (Camera2 into a
 * {@link TextureView}) — and foreign views created by class name.
 */
final class RnHost {
    private RnHost() {}

    /**
     * A page showing {@code url}, and going only where
     * {@link RnBridge#nativeSource} allows (L6-F44); null when that is not
     * {@code url} itself.
     */
    static View web(Activity activity, String url) {
        return RnBridge.nativeSource(url) == Rn.SOURCE_WEB ? new Page(activity, url) : null;
    }

    /**
     * A web page, while it is on the screen: a {@link WebView} runs its
     * page, sound and timers too, until it is ended, and does not come back
     * once the process that draws it is gone.
     */
    static final class Page extends FrameLayout {
        private final String url;
        private WebView web;

        Page(Context context, String url) {
            super(context);
            this.url = url;
            load();
        }

        private void load() {
            web = new WebView(getContext());
            web.getSettings().setAllowFileAccess(false);
            web.getSettings().setAllowContentAccess(false);
            web.setWebViewClient(new WebViewClient() {
                // Links, redirects, scripts' navigations, and new windows (which
                // open here: multiple windows are off) all ask first.
                @Override
                public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                    return RnBridge.nativeSource(request.getUrl().toString()) != Rn.SOURCE_WEB;
                }

                // Android takes the process of a page out of sight for its
                // memory. Unanswered, it would end the application too.
                @Override
                public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
                    if (view == web) {
                        end();
                        // A page that crashed waits for the person to come
                        // back, and does not crash again and again.
                        if (!detail.didCrash() && getWindowVisibility() == VISIBLE) {
                            load();
                        }
                    }
                    return true;
                }
            });
            addView(web);
            web.loadUrl(url);
        }

        private void end() {
            if (web != null) {
                WebView ended = web;
                web = null;
                removeView(ended);
                ended.destroy();
            }
        }

        @Override
        protected void onWindowVisibilityChanged(int visibility) {
            super.onWindowVisibilityChanged(visibility);
            if (visibility == VISIBLE && web == null) {
                load();
            }
        }

        /** Who comes back at once finds a window that was never hidden. */
        @Override
        public void onWindowFocusChanged(boolean focused) {
            super.onWindowFocusChanged(focused);
            if (focused && web == null && isAttachedToWindow()) {
                load();
            }
        }

        @Override
        protected void onDetachedFromWindow() {
            super.onDetachedFromWindow();
            // One that is only moved is attached again by then.
            RnBridge.main().post(new Runnable() {
                @Override
                public void run() {
                    if (!isAttachedToWindow()) {
                        end();
                    }
                }
            });
        }
    }

    /** The page title a page shows (null before it loads). */
    static String webTitle(View view) {
        WebView web = view instanceof Page ? ((Page) view).web : null;
        return web == null ? null : web.getTitle();
    }

    /**
     * A video view playing {@code source} — a path, an http(s) URL, or
     * another application's document — with controls; null for anything else.
     */
    static View media(Activity activity, String source) {
        Uri uri;
        switch (RnBridge.nativeSource(source)) {
            case Rn.SOURCE_WEB: uri = Uri.parse(source); break;
            case Rn.SOURCE_DOCUMENT: uri = RnDocuments.foreign(activity, Uri.parse(source)); break;
            case Rn.SOURCE_FILE: uri = Uri.fromFile(new java.io.File(source)); break;
            default: uri = null; break;
        }
        if (uri == null) {
            return null;
        }
        VideoView video = new VideoView(activity);
        MediaController controls = new MediaController(activity);
        controls.setAnchorView(video);
        video.setMediaController(controls);
        video.setVideoURI(uri);
        return video;
    }

    /** Whether the application may use the camera now. */
    static boolean cameraAllowed(Context context) {
        return context.getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
            && context.checkSelfPermission(Manifest.permission.CAMERA)
                == PackageManager.PERMISSION_GRANTED;
    }

    /** A live preview of camera {@code device} (by the host's index). */
    static View camera(Activity activity, int device) {
        return new Preview(activity, device);
    }

    /**
     * Shows a camera for as long as there is a texture to show it on (main
     * thread, the camera's callbacks too). Android opens a camera, sets a
     * session up, and says that another application took it, each in a later
     * turn: what it hands over then is closed when there is no texture any
     * more, or the camera would stay on, and no application, this one
     * neither, would get it.
     */
    private static final class Preview extends TextureView
        implements TextureView.SurfaceTextureListener {
        private final int device;
        /** The texture there is, or null. */
        private SurfaceTexture texture;
        /** Whether Android was asked for the camera and has not answered. */
        private boolean opening;
        private CameraDevice camera;
        private Surface surface;

        Preview(Activity activity, int device) {
            super(activity);
            this.device = device;
            setSurfaceTextureListener(this);
        }

        @Override
        public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) {
            this.texture = texture;
            open();
        }

        @Override
        public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) {}

        @Override
        public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
            this.texture = null;
            close(camera);
            return true;
        }

        @Override
        public void onSurfaceTextureUpdated(SurfaceTexture texture) {}

        /** In front again, perhaps after the application that took the camera. */
        @Override
        public void onWindowFocusChanged(boolean focused) {
            super.onWindowFocusChanged(focused);
            if (focused) {
                open();
            }
        }

        private void open() {
            if (texture == null || camera != null || opening || !cameraAllowed(getContext())) {
                return;
            }
            CameraManager manager =
                (CameraManager) getContext().getSystemService(Context.CAMERA_SERVICE);
            try {
                String[] ids = manager.getCameraIdList();
                if (device < 0 || device >= ids.length) {
                    return;
                }
                opening = true;
                manager.openCamera(ids[device], new CameraDevice.StateCallback() {
                    @Override
                    public void onOpened(CameraDevice opened) {
                        opening = false;
                        if (texture == null) {
                            opened.close();
                            return;
                        }
                        // The texture may be another one, that came since.
                        camera = opened;
                        show(opened);
                    }

                    @Override
                    public void onDisconnected(CameraDevice taken) {
                        opening = false;
                        close(taken);
                    }

                    @Override
                    public void onError(CameraDevice failed, int error) {
                        opening = false;
                        close(failed);
                    }
                }, null);
            } catch (CameraAccessException | RuntimeException unavailable) {
                // No camera now: the preview stays empty.
                opening = false;
            }
        }

        private void show(final CameraDevice opened) {
            try {
                surface = new Surface(texture);
                final CaptureRequest.Builder request =
                    opened.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                request.addTarget(surface);
                opened.createCaptureSession(Collections.singletonList(surface),
                    new CameraCaptureSession.StateCallback() {
                        @Override
                        public void onConfigured(CameraCaptureSession session) {
                            if (camera != opened) {
                                return;
                            }
                            try {
                                session.setRepeatingRequest(request.build(), null, null);
                            } catch (CameraAccessException | RuntimeException gone) {
                                close(opened);
                            }
                        }

                        @Override
                        public void onConfigureFailed(CameraCaptureSession session) {
                            close(opened);
                        }
                    }, null);
            } catch (CameraAccessException | RuntimeException gone) {
                close(opened);
            }
        }

        /** Closes {@code which}, and forgets it if it is the one shown. */
        private void close(CameraDevice which) {
            if (which == null) {
                return;
            }
            which.close();
            if (which == camera) {
                camera = null;
                if (surface != null) {
                    surface.release();
                    surface = null;
                }
            }
        }
    }

    /**
     * A foreign view of {@code className}, made with its
     * {@code (Context)} constructor, or null when there is no such class.
     */
    static View byClass(Activity activity, String className) {
        try {
            Class<?> type = Class.forName(className, true, activity.getClassLoader());
            Object made = type.getConstructor(Context.class).newInstance(activity);
            return made instanceof View ? (View) made : null;
        } catch (ReflectiveOperationException | RuntimeException missing) {
            return null;
        }
    }

    /** Tags a foreign view so it reports input and hit-tests like the rest. */
    static void adopt(View view, long window, int tag) {
        if (view.getTag() == null) {
            view.setTag(new RnViews.Tag(window, tag, Rn.FOREIGN));
        }
    }
}
