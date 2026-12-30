// Finder control, limited to temporary test bundles in an owned lab.
ObjC.import('AppKit')
ObjC.import('CoreGraphics')

function available(object) {
    return object && !object.isNil()
}

function flag(url, key) {
    const result = Ref()
    if (!url.getResourceValueForKeyError(result, key, undefined) || !available(result[0])) return undefined
    return result[0].js
}

function localFolder(url) {
    return url.isFileURL && flag(url, $.NSURLIsSymbolicLinkKey) === false &&
        flag(url, $.NSURLIsDirectoryKey) === true && flag(url, $.NSURLVolumeIsLocalKey) === true &&
        flag(url, $.NSURLIsUbiquitousItemKey) !== true
}

function prepareIcons(fm, folders, iconClass, descriptor, deadline) {
    const seen = new Set()
    const keys = [$.NSURLIsDirectoryKey, $.NSURLIsSymbolicLinkKey, $.NSURLVolumeIsLocalKey]
    let prepared = 0
    for (let i = 0; i < folders.count; i++) {
        if (Date.now() >= deadline) break
        const directory = folders.objectAtIndex(i)
        if (!localFolder(directory)) continue
        const files = fm.contentsOfDirectoryAtURLIncludingPropertiesForKeysOptionsError(
            directory, keys, $.NSDirectoryEnumerationSkipsHiddenFiles, undefined)
        if (!available(files)) continue
        for (let j = 0; j < files.count; j++) {
            if (Date.now() >= deadline || seen.size >= 18) return prepared
            const url = files.objectAtIndex(j)
            if (!/^Cell[0-9]{3}\.app$/.test(url.lastPathComponent.js) || !localFolder(url)) continue
            // A path URL and a file reference can name the same app but
            // occupy different entries in the system icon cache.
            const ref = url.fileReferenceURL
            if (!available(ref)) continue
            const id = ref.absoluteString.js
            if (seen.has(id)) continue
            seen.add(id)
            const icon = iconClass.alloc.initWithBundleURL(ref)
            if (available(icon) && available(icon.prepareImageForDescriptor(descriptor))) prepared++
        }
    }
    return prepared
}

function run(argv) {
    if (argv.length !== 1 || !/^\/Users\/Shared\/reims-load-[A-Za-z0-9]{10}\/group-[a-f0-9]{32}\.noindex$/.test(argv[0])) throw Error('test folder required')
    const fm = $.NSFileManager.defaultManager
    const root = $.NSURL.fileURLWithPathIsDirectory(argv[0],true)
    if (!localFolder(root) || !fm.contentsEqualAtPathAndPath(argv[0]+'/.owner',root.URLByDeletingLastPathComponent.path.js+'/.load-guard')) throw Error('lab marker')
    const process = $.NSProcessInfo.processInfo
    if (Number(process.operatingSystemVersion.majorVersion) !== 26 ||
        process.isLowPowerModeEnabled || Number(process.thermalState) >= 2) return
    const framework = $.NSBundle.bundleWithPath('/System/Library/PrivateFrameworks/IconServices.framework')
    if (!available(framework) || !framework.load) return
    const iconClass = $.NSClassFromString('ISBundleIcon')
    const descriptionClass = $.NSClassFromString('ISImageDescriptor')
    if (!available(iconClass) || !available(descriptionClass) ||
        !iconClass.instancesRespondToSelector($.NSSelectorFromString('initWithBundleURL:')) ||
        !iconClass.instancesRespondToSelector($.NSSelectorFromString('prepareImageForDescriptor:')) ||
        !descriptionClass.instancesRespondToSelector($.NSSelectorFromString('initWithSize:scale:'))) return
    const screen = $.NSScreen.mainScreen
    if (!available(screen)) return
    const descriptor = descriptionClass.alloc.initWithSizeScale($.CGSizeMake(64, 64), screen.backingScaleFactor)
    const workspace = $.NSWorkspace.sharedWorkspace
    if (!available(descriptor) || !workspace.respondsToSelector($.NSSelectorFromString('currentIconAppearanceConfiguration')) ||
        !descriptor.respondsToSelector($.NSSelectorFromString('applyIconAppearanceConfiguration:')) ||
        !descriptor.respondsToSelector($.NSSelectorFromString('setBackgroundStyle:'))) return
    descriptor.backgroundStyle = $.NSBackgroundStyleEmphasized
    descriptor.applyIconAppearanceConfiguration(workspace.currentIconAppearanceConfiguration)
    const choices = $.NSArray.arrayWithObject(root)
    const before = Date.now()
    const n = prepareIcons(fm, choices, iconClass, descriptor, before + 4000)
    return n+','+(Date.now()-before)
}
