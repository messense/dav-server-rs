#[cfg(feature = "memfs")]
mod contract_tests {
    use dav_server::{
        davpath::DavPath,
        fs::{DavAcl, FsError, GuardedFileSystem},
        memfs::MemFs,
    };

    #[tokio::test]
    async fn unguarded_filesystems_keep_optional_protocol_hooks_unimplemented() {
        let fs = *MemFs::new();
        let path = DavPath::new("/file.txt").unwrap();

        assert_eq!(
            GuardedFileSystem::get_acl(&fs, &path, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::set_acl(&fs, &path, DavAcl::default(), &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::current_user_privileges(&fs, &path, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::version_control(&fs, &path, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::checkout(&fs, &path, false, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::checkin(&fs, &path, false, false, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::uncheckout(&fs, &path, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
        assert_eq!(
            GuardedFileSystem::version_history(&fs, &path, &())
                .await
                .unwrap_err(),
            FsError::NotImplemented
        );
    }
}
