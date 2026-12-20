package so.stencil.platform;

import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.service.quicksettings.Tile;
import android.service.quicksettings.TileService;
import android.util.Log;

/**
 * Quick Settings tile that opens the host activity with the deep link declared
 * in its {@code so.stencil.platform.tile_uri} manifest meta-data.
 */
public final class StencilTileService extends TileService {
    private static final String TAG = "stencil";
    private static final String META_URI = "so.stencil.platform.tile_uri";

    @Override
    public void onStartListening() {
        super.onStartListening();
        Tile tile = getQsTile();
        if (tile != null) {
            tile.setState(Tile.STATE_INACTIVE);
            tile.updateTile();
        }
    }

    @Override
    public void onClick() {
        super.onClick();
        String uri = resolveTileUri();
        Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(uri));
        intent.setClass(this, StencilActivity.class);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                PendingIntent pending = PendingIntent.getActivity(
                        this,
                        0x5710,
                        intent,
                        PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
                startActivityAndCollapse(pending);
            } else {
                startActivityAndCollapseLegacy(intent);
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "quick settings tile launch failed", e);
        }
    }

    @SuppressWarnings("deprecation")
    private void startActivityAndCollapseLegacy(Intent intent) {
        startActivityAndCollapse(intent);
    }

    private String resolveTileUri() {
        try {
            ServiceInfo info = getPackageManager().getServiceInfo(
                    new ComponentName(this, StencilTileService.class),
                    PackageManager.GET_META_DATA);
            Bundle meta = info.metaData;
            if (meta != null) {
                String value = meta.getString(META_URI);
                if (value != null && !value.isEmpty()) {
                    return value;
                }
            }
        } catch (PackageManager.NameNotFoundException e) {
            Log.w(TAG, "tile meta-data missing", e);
        }
        return "stencil://cockpit";
    }
}
