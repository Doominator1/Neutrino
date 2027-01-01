package dev.neutrino.client;

import android.annotation.SuppressLint;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.os.Process;

/**
 * Sends this device's microphone while it lives, with the platform's echo
 * cancelling: the host's sound comes out of the speaker next to it.
 */
final class Microphone {
    private static final int RATE = 48000, BLOCK = RATE / 100;

    private final Thread thread;
    private volatile boolean stop;

    /** `failed` is called, on any thread, if it can't be used. */
    Microphone(long handle, Runnable failed) {
        thread = new Thread(() -> run(handle, failed), "microphone");
        thread.start();
    }

    /** Nothing is sent once this returns (before disconnecting). */
    void stop() {
        stop = true;
        try {
            thread.join();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    @SuppressLint("MissingPermission")
    private void run(long handle, Runnable failed) {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
        int min = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord in = new AudioRecord(MediaRecorder.AudioSource.VOICE_COMMUNICATION, RATE,
                AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, Math.max(min, BLOCK * 2 * 4));
        try {
            in.startRecording();
            short[] block = new short[BLOCK];
            while (!stop) {
                int n = in.read(block, 0, BLOCK);
                if (n < 0) throw new IllegalStateException("read: " + n);
                Native.sendMic(handle, block, n);
            }
        } catch (IllegalStateException e) {
            android.util.Log.w("Neutrino", "microphone: " + e);
            failed.run();
        } finally {
            in.release();
        }
    }
}
